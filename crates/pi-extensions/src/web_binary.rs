//! The byte model behind `Blob`, `File` and (later) `FormData` payloads.
//!
//! # Why Rust owns the bytes and JS owns the object
//!
//! A `Blob` is two things at once, and they have different owners. Its
//! *identity* is observable — `formData.get("f")` must hand back the very
//! `File` that was appended, and `blob.slice(1, 2)` must be a different
//! object from `blob` — so the object itself has to be a live JS value.
//! Its *contents* are the opposite: an immutable `Vec<u8>` with a size, a
//! media type and a slice range, all of which are pure functions of what
//! the constructor was handed.
//!
//! So the bytes live here, behind an integer handle, and the prelude's
//! class holds the handle in a private slot. That is the same division
//! [`crate::web_platform`] draws for the User Timing buffer, and it is
//! the reason `Blob.prototype.size` can be a getter that asks the host
//! rather than a number frozen into the object at construction: an
//! extension cannot get at the backing store to disagree with it.
//!
//! # Why a handle and not a JS-side `Uint8Array`
//!
//! The obvious alternative is to keep the bytes in a `Uint8Array` in the
//! private slot and have Rust compute only the derived numbers. It is
//! cheaper, and it is wrong: a `Blob` is immutable, and a JS-side buffer
//! is not. Anything that can reach the slot — a `bytes()` result the
//! extension kept, a structured clone, a debugger — could write through
//! it and change a `Blob`'s contents behind the host's back. Owning the
//! bytes makes that impossible by construction rather than by discipline.
//!
//! # Reclamation
//!
//! The store would leak one `Vec<u8>` per `Blob` for the life of the
//! runtime if nothing ever freed it, and QuickJS has no destructor hook
//! for a host value. `FinalizationRegistry` is the answer and the engine
//! has it: `installBinaryGlobals` registers every object it hands out and
//! the prelude's registry callback calls [`BinaryStore::release`]. Until
//! the collector runs the handle is still live, which is exactly the
//! window the spec's own lifetime rules describe.

use std::collections::HashMap;

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;
use parking_lot::Mutex as ParkingMutex;
use serde_json::{json, Value};

/// One `Blob` or `File`, as Rust sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BlobRecord {
    /// The bytes. Never handed to JS directly — it crosses as base64,
    /// which is the same convention every codec op in this crate uses.
    bytes: Vec<u8>,
    /// The normalised media type, already lowercased or already empty.
    mime: String,
    /// `File`'s `name`, absent on a plain `Blob`.
    ///
    /// `slice()` drops it, so this is an `Option` rather than a `String`:
    /// the difference between a `File` and a `Blob` sliced from one is
    /// observable through `name` and `lastModified`.
    name: Option<String>,
    /// `File`'s `lastModified`, in epoch milliseconds.
    last_modified: Option<i64>,
}

impl BlobRecord {
    /// The JSON the prelude reads the accessors back from.
    fn to_json(&self) -> Value {
        json!({
            "size": self.bytes.len(),
            "type": self.mime,
            "name": self.name,
            "lastModified": self.last_modified,
        })
    }
}

/// One element of a `BlobPart[]`, already reduced to something Rust can
/// hold.
///
/// The reduction to these three shapes happens in JS because that is where
/// the values are: `String(part)` for everything that is not binary, and a
/// base64 hop for the two that are. What Rust owns is the concatenation
/// and the resulting `size`, which is the part the spec is actually
/// ambiguous about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Part {
    /// A string, encoded as UTF-8. `new Blob([1])` is `1`, not a
    /// `TypeError` — measured on node v24.16.0, and the opposite of what
    /// the WebIDL `sequence<BlobPart>` conversion suggests.
    Utf8(String),
    /// Raw bytes from an `ArrayBuffer`, a `TypedArray` or a `DataView`.
    Bytes(Vec<u8>),
    /// A nested `Blob` or `File`, by handle.
    ///
    /// The child's media type is *not* inherited: `new Blob([new Blob([], {type: "t/x"})]).type`
    /// is `""` on node. Only the bytes carry over.
    Nested(u64),
}

/// The blobs this host is holding for the current runtime.
///
/// Created with the runtime and dropped with it, the same lifetime
/// [`crate::web_platform::PerformanceState`] has, so a second extension in
/// the same host cannot read or release the first one's blobs.
#[derive(Debug, Default)]
pub(crate) struct BinaryStore {
    inner: ParkingMutex<StoreInner>,
}

#[derive(Debug, Default)]
struct StoreInner {
    /// Monotonic, so a released handle is never handed out twice and an
    /// extension cannot forge one by guessing.
    next: u64,
    blobs: HashMap<u64, BlobRecord>,
}

impl BinaryStore {
    /// A store with no blobs in it.
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Store `record` and return the handle that names it.
    pub(crate) fn insert(&self, record: BlobRecord) -> u64 {
        let mut inner = self.inner.lock();
        // 0 is never a valid handle: JS reads a missing slot as "no
        // handle", so starting the counter at 1 keeps "absent" and "the
        // first blob" different values.
        inner.next += 1;
        let handle = inner.next;
        inner.blobs.insert(handle, record);
        handle
    }

    /// Read one blob back.
    pub(crate) fn get(&self, handle: u64) -> Option<BlobRecord> {
        self.inner.lock().blobs.get(&handle).cloned()
    }

    /// Drop one blob. A handle that is already gone is not an error: the
    /// finalizer can fire twice for a handle a `slice()` result replaced,
    /// and freeing twice must be as cheap as freeing once.
    pub(crate) fn release(&self, handle: u64) {
        self.inner.lock().blobs.remove(&handle);
    }

    /// How many blobs are live. For tests and for the leak assertion in
    /// the differential gate; not on any hot path.
    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.inner.lock().blobs.len()
    }
}

/// Why a `Blob` construction or read was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum BinaryError {
    /// The op named a handle this store does not have.
    ///
    /// Reachable two ways: a `FinalizationRegistry` callback that fires
    /// after the object was already explicitly released, and a stale
    /// handle smuggled in through `__pi_node_call` by an extension that
    /// is reaching past the public surface. Both are `TypeError` on node.
    UnknownHandle(u64),
}

impl BinaryError {
    /// The `name` the thrown error carries.
    pub(crate) fn name(&self) -> &'static str {
        "TypeError"
    }

    /// The `message` node's `TypeError` carries for a detached blob.
    pub(crate) fn message(&self) -> String {
        match self {
            Self::UnknownHandle(_) => "The blob handle is not live in this host".to_string(),
        }
    }

    /// The error as the JSON envelope the prelude turns back into a throw.
    pub(crate) fn to_json(&self) -> Value {
        json!({
            "name": self.name(),
            "message": self.message(),
        })
    }
}

/// Normalise a media type the way node does.
///
/// Measured on v24.16.0, and it is not what either the spec or intuition
/// says:
///
/// * ASCII-lowercased — `"TEXT/Plain"` becomes `"text/plain"`.
/// * Spaces are **kept**: `" a b "` stays `" a b "`.
/// * One character outside printable ASCII voids the whole string.
///   `"a\tb"`, `"a\u{7f}b"` and `"\u{80}"` all become `""` — it is not
///   that the odd character is dropped, because dropping it from `"a\tb"`
///   would leave `"ab"` and node leaves `""`.
pub(crate) fn normalise_mime(raw: Option<&str>) -> String {
    let Some(raw) = raw else {
        return String::new();
    };
    // Printable ASCII is 0x20..=0x7E. Anything else — control characters,
    // DEL, and every code point above it — voids the type.
    if !raw.chars().all(|c| (' '..='~').contains(&c)) {
        return String::new();
    }
    raw.to_ascii_lowercase()
}

/// Concatenate `parts` into the bytes of one blob.
fn assemble(parts: &[Part], store: &BinaryStore) -> Result<Vec<u8>, Value> {
    let mut bytes = Vec::new();
    for part in parts {
        match part {
            Part::Utf8(text) => bytes.extend_from_slice(text.as_bytes()),
            Part::Bytes(raw) => bytes.extend_from_slice(raw),
            Part::Nested(handle) => {
                let child = store
                    .get(*handle)
                    .ok_or(BinaryError::UnknownHandle(*handle))
                    .map_err(|error| error.to_json())?;
                bytes.extend_from_slice(&child.bytes);
            }
        }
    }
    Ok(bytes)
}

/// Decode bytes as UTF-8 with the replacement character, which is what
/// `Blob.prototype.text()` does.
///
/// `String::from_utf8_lossy` is the same rule, and taking it rather than
/// writing a decoder is the point: an invalid sequence becomes U+FFFD and
/// the call still resolves.
fn decode_utf8(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// Encode bytes as standard base64, the wire shape every codec op in this
/// crate already uses.
fn encode_base64(bytes: &[u8]) -> String {
    BASE64.encode(bytes)
}

/// One `webBinary.*` operation.
///
/// `Ok` carries the value, `Err` carries the JSON of a throwable — the
/// same contract [`crate::web_platform::performance_call`] has, so both
/// fold into one envelope in the host.
pub(crate) fn binary_call(op: &str, args: &Value, store: &BinaryStore) -> Result<Value, Value> {
    let handle_arg = |key: &str| args.get(key).and_then(Value::as_u64);
    match op {
        "webBinary.create" => {
            let parts = read_parts(args, store)?;
            let bytes = assemble(&parts, store)?;
            let record = BlobRecord {
                bytes,
                mime: normalise_mime(args.get("mime").and_then(Value::as_str)),
                name: args.get("name").and_then(Value::as_str).map(str::to_string),
                last_modified: args.get("lastModified").and_then(Value::as_i64),
            };
            let size = record.bytes.len();
            let handle = store.insert(record);
            let mut out = store
                .get(handle)
                .expect("a handle just inserted is live")
                .to_json();
            out["handle"] = json!(handle);
            debug_assert_eq!(out["size"], json!(size));
            Ok(out)
        }
        "webBinary.info" => {
            let handle = handle_arg("handle").unwrap_or(0);
            Ok(live(store, handle)?.to_json())
        }
        // The two bounds arrive already coerced and clamped. That is not
        // a shortcut: `undefined`, `NaN`, `"2"` and `1.7` are all *JS*
        // values with JS coercion rules, and `NaN` in particular cannot
        // cross a JSON envelope at all — `serde_json` has no NaN, so
        // `json!(f64::NAN)` is `null` and the host would read an
        // explicit `NaN` as "absent". The prelude therefore does
        // `toInteger` + clamp, and this side keeps only the ordering and
        // the copy. The coercion table itself is pinned to node by
        // `tests/web_binary.rs` rather than by a unit test here, because
        // what it has to agree with is node and not this module.
        "webBinary.slice" => {
            let handle = handle_arg("handle").unwrap_or(0);
            let record = live(store, handle)?;
            let start = args.get("start").and_then(Value::as_u64).unwrap_or(0) as usize;
            let end = args
                .get("end")
                .and_then(Value::as_u64)
                .unwrap_or(record.bytes.len() as u64) as usize;
            // `slice` is a `Blob` method, so a `File` sliced through it
            // loses its name and its timestamp — measured, and the reason
            // `BlobRecord::name` is an `Option`.
            // An inverted range is empty rather than reordered: `slice(4, 2)`
            // is 0 bytes on node. Written as a `match` instead of a range
            // expression because `&v[4..2]` panics, and a panic crossing
            // this boundary would take the whole host down over a bad index.
            let from = start.min(record.bytes.len());
            let to = end.min(record.bytes.len());
            let bytes = if from >= to {
                Vec::new()
            } else {
                record.bytes[from..to].to_vec()
            };
            let sliced = BlobRecord {
                bytes,
                mime: normalise_mime(args.get("mime").and_then(Value::as_str)),
                name: None,
                last_modified: None,
            };
            let new_handle = store.insert(sliced);
            let mut out = live(store, new_handle)?.to_json();
            out["handle"] = json!(new_handle);
            Ok(out)
        }
        "webBinary.readText" => {
            let handle = handle_arg("handle").unwrap_or(0);
            Ok(json!({ "text": decode_utf8(&live(store, handle)?.bytes) }))
        }
        "webBinary.readBase64" => {
            let handle = handle_arg("handle").unwrap_or(0);
            Ok(json!({ "base64": encode_base64(&live(store, handle)?.bytes) }))
        }
        // A no-op on an unknown handle rather than a throw: the
        // finalizer can fire for a handle already released, and that is
        // not an error condition.
        "webBinary.release" => {
            store.release(handle_arg("handle").unwrap_or(0));
            Ok(Value::Null)
        }
        _ => Err(unknown_op(op)),
    }
}

/// Fetch one blob or fail with the refusal the prelude turns into a throw.
///
/// The error is already JSON because every caller of this is inside
/// `binary_call`, whose error type is the envelope and not the domain
/// type: the conversion happens once, here, rather than at each of the
/// five call sites.
fn live(store: &BinaryStore, handle: u64) -> Result<BlobRecord, Value> {
    store
        .get(handle)
        .ok_or(BinaryError::UnknownHandle(handle))
        .map_err(|error| error.to_json())
}

/// Read the `parts` array, resolving nested handles as it goes.
fn read_parts(args: &Value, store: &BinaryStore) -> Result<Vec<Part>, Value> {
    let Some(raw) = args.get("parts").and_then(Value::as_array) else {
        return Ok(Vec::new());
    };
    let mut parts = Vec::with_capacity(raw.len());
    for part in raw {
        let kind = part.get("kind").and_then(Value::as_str).unwrap_or("utf8");
        match kind {
            "utf8" => parts.push(Part::Utf8(
                part.get("text")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
            )),
            "bytes" => {
                let encoded = part.get("base64").and_then(Value::as_str).unwrap_or("");
                parts.push(Part::Bytes(BASE64.decode(encoded).map_err(|_| {
                    json!({
                        "name": "TypeError",
                        "message": "the host sent a blob part that is not base64",
                    })
                })?));
            }
            "nested" => {
                let handle = part.get("handle").and_then(Value::as_u64).unwrap_or(0);
                // Checked here as well as in `assemble` so a bad handle is
                // reported before any bytes are copied.
                live(store, handle)?;
                parts.push(Part::Nested(handle));
            }
            other => {
                return Err(json!({
                    "name": "TypeError",
                    "message": format!("unknown blob part kind `{other}`"),
                }));
            }
        }
    }
    Ok(parts)
}

/// The refusal envelope for an op this build does not have.
fn unknown_op(op: &str) -> Value {
    json!({
        "code": "ERR_PI_UNSUPPORTED_OP",
        "name": "Error",
        "message": format!("pi extension host has no operation `{op}`"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store_with(bytes: &[u8], mime: &str) -> (BinaryStore, u64) {
        let store = BinaryStore::new();
        let handle = store.insert(BlobRecord {
            bytes: bytes.to_vec(),
            mime: normalise_mime(Some(mime)),
            name: None,
            last_modified: None,
        });
        (store, handle)
    }

    fn create(store: &BinaryStore, args: Value) -> Value {
        binary_call("webBinary.create", &args, store).expect("create succeeds")
    }

    #[test]
    fn mime_is_ascii_lowercased_and_spaces_survive() {
        assert_eq!(normalise_mime(Some("TEXT/Plain")), "text/plain");
        assert_eq!(normalise_mime(Some("  text/plain  ")), "  text/plain  ");
        assert_eq!(normalise_mime(Some("")), "");
        assert_eq!(normalise_mime(None), "");
    }

    #[test]
    fn one_character_outside_printable_ascii_voids_the_whole_type() {
        // Measured on node: dropping the odd character would leave "ab",
        // and node leaves "".
        for raw in ["a\tb", "a\u{7f}b", "\u{80}", "tëxt/plain"] {
            assert_eq!(normalise_mime(Some(raw)), "", "{raw:?}");
        }
    }

    #[test]
    fn a_non_string_type_is_stringified_first() {
        // `new Blob([], {type: 5}).type` is "5" on node, so the coercion
        // happens before the printable-ASCII check.
        assert_eq!(normalise_mime(Some("5")), "5");
    }

    #[test]
    fn parts_concatenate_in_order() {
        let store = BinaryStore::new();
        let out = create(
            &store,
            json!({ "parts": [
                { "kind": "utf8", "text": "héllo" },
                { "kind": "bytes", "base64": BASE64.encode([1u8, 2, 3]) },
            ]}),
        );
        assert_eq!(out["size"], json!(9), "the e-acute is two UTF-8 bytes");
        assert_eq!(out["type"], json!(""));
    }

    #[test]
    fn a_nested_blob_contributes_bytes_but_not_its_type() {
        let (store, inner) = store_with(b"ab", "t/x");
        let out = create(
            &store,
            json!({ "parts": [{ "kind": "nested", "handle": inner }] }),
        );
        assert_eq!(out["size"], json!(2));
        assert_eq!(out["type"], json!(""), "the inner type is not inherited");
    }

    #[test]
    fn a_file_keeps_its_name_and_timestamp_and_a_slice_drops_both() {
        let store = BinaryStore::new();
        let created = create(
            &store,
            json!({
                "parts": [{ "kind": "utf8", "text": "abcdef" }],
                "name": "a.TXT",
                "lastModified": 7,
            }),
        );
        let handle = created["handle"].as_u64().expect("a handle");
        assert_eq!(created["name"], json!("a.TXT"));

        let sliced = binary_call(
            "webBinary.slice",
            &json!({ "handle": handle, "start": 1, "end": 3 }),
            &store,
        )
        .expect("slice succeeds");
        assert_eq!(sliced["size"], json!(2));
        assert_eq!(sliced["name"], Value::Null);
        assert_eq!(sliced["lastModified"], Value::Null);
    }

    #[test]
    fn text_decodes_with_the_replacement_character() {
        let (store, handle) = store_with(&[0xff, 0x41], "");
        let out = binary_call("webBinary.readText", &json!({ "handle": handle }), &store)
            .expect("read succeeds");
        assert_eq!(out["text"], json!("\u{fffd}A"));
    }

    #[test]
    fn base64_round_trips() {
        let bytes: Vec<u8> = (0u8..=255).collect();
        let (store, handle) = store_with(&bytes, "");
        let out = binary_call("webBinary.readBase64", &json!({ "handle": handle }), &store)
            .expect("read succeeds");
        let decoded = BASE64
            .decode(out["base64"].as_str().expect("a string"))
            .expect("valid");
        assert_eq!(decoded, bytes);
    }

    #[test]
    fn release_frees_and_reading_a_dead_handle_is_a_type_error() {
        let (store, handle) = store_with(b"x", "");
        assert_eq!(store.len(), 1);
        binary_call("webBinary.release", &json!({ "handle": handle }), &store)
            .expect("release succeeds");
        assert_eq!(store.len(), 0);
        // A second release is the finalizer firing twice, not an error.
        binary_call("webBinary.release", &json!({ "handle": handle }), &store)
            .expect("release is idempotent");

        let err = binary_call("webBinary.info", &json!({ "handle": handle }), &store)
            .expect_err("a dead handle is refused");
        assert_eq!(err["name"], json!("TypeError"));
    }

    #[test]
    fn handles_are_never_reused() {
        let store = BinaryStore::new();
        let first = store.insert(BlobRecord {
            bytes: vec![1],
            mime: String::new(),
            name: None,
            last_modified: None,
        });
        store.release(first);
        let second = store.insert(BlobRecord {
            bytes: vec![2],
            mime: String::new(),
            name: None,
            last_modified: None,
        });
        assert_ne!(first, second);
        assert!(store.get(first).is_none(), "a released handle stays dead");
    }

    #[test]
    fn an_unknown_op_is_refused_rather_than_panicking() {
        let store = BinaryStore::new();
        let err = binary_call("webBinary.nope", &json!({}), &store).expect_err("unknown op");
        assert_eq!(err["code"], json!("ERR_PI_UNSUPPORTED_OP"));
    }

    #[test]
    fn a_panic_while_the_lock_is_held_does_not_kill_the_store() {
        // `parking_lot` does not poison, which is the property wanted
        // here: a panic in host-owned code must not turn a recoverable
        // bug into a permanently dead host. `web_platform`'s buffer has
        // the same requirement, which is why it recovers rather than
        // propagating.
        let store = std::sync::Arc::new(BinaryStore::new());
        let worker = std::sync::Arc::clone(&store);
        let _ = std::thread::spawn(move || {
            let _guard = worker.inner.lock();
            panic!("boom");
        })
        .join();
        let handle = store.insert(BlobRecord {
            bytes: vec![7],
            mime: String::new(),
            name: None,
            last_modified: None,
        });
        assert_eq!(store.get(handle).map(|blob| blob.bytes), Some(vec![7]));
    }
}
