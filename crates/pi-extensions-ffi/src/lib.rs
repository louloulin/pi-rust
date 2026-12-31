//! The one `unsafe` island of the pi extension host.
//!
//! # Why this crate exists
//!
//! `pi-extensions` is `#![forbid(unsafe_code)]`, and that is worth keeping:
//! the host parses untrusted extension source and mediates filesystem,
//! network and process access, so "no unsafe in this crate" is a property a
//! reviewer can check without reading 10,000 lines.
//!
//! But `rquickjs-core` 0.13 made `TypedArray::as_bytes` an `unsafe fn`. Its
//! contract is narrow and the host already satisfies it — the slice is read
//! and dropped inside one synchronous host call, with no JavaScript run in
//! between — so the only question is *where* the `unsafe` keyword lives. The
//! answer is here, behind a completely safe API, so the rest of the crate
//! keeps its guarantee.
//!
//! # What "safe" means for the functions below
//!
//! Both take a borrow of the engine value and return a borrow of the same
//! lifetime, so the caller cannot hold the bytes past the value they came
//! from — the one way this could go wrong. Neither can run JavaScript,
//! which is the other half of the underlying contract.
//!
//! A detached buffer is not an error here: `TypedArray::as_bytes` returns
//! `None`, and the functions here pass that through, because a caller that
//! already treats "no payload" as an empty payload should not have to tell
//! the two apart.
//!
//! # Why the writable view needs no new engine API
//!
//! [`typed_array_bytes_mut`] is the one function here that hands out a
//! `&mut [u8]`, and it is worth saying where its `unsafe` comes from,
//! because the answer is not "rquickjs does not expose it".
//!
//! rquickjs 0.14 *does* — [`TypedArray::as_raw`] is a **safe** function
//! returning `NonNull<[u8]>`. Its documentation states the contract
//! precisely: the pointer is valid only until the next time JavaScript
//! runs, because JavaScript can write through it, detach the buffer, or
//! reallocate a resizable buffer's backing store. That is a safe signature
//! on purpose: the engine is handing out a pointer whose *lifetime* the
//! caller has to reason about, and it declines to launder that into a
//! reference itself. Turning it into `&mut [u8]` is the one step that has
//! to be `unsafe`, and it belongs on this side of the line, in the crate
//! whose whole reason to exist is to be the place that step is made.
//!
//! # The one function that is not about bytes
//!
//! [`value_truthy`] is the second kind of `unsafe` this crate holds, and it
//! is here for the same reason with a different cause: the engine *has*
//! the answer — `JS_ToBool` is what `!value` compiles to inside
//! JavaScript — but `rquickjs-core` 0.14 exposes it only as a bare FFI
//! symbol, and a host that wants ECMAScript's `ToBoolean` has to either
//! call it or re-derive the falsy set. Calling it is the answer: the falsy
//! set is `undefined`, `null`, `false`, `+0`, `-0`, `NaN`, `0n` and `""`,
//! and a host that spells it out is a second opinion about a list the
//! engine can change in a patch release.

#![deny(unsafe_op_in_unsafe_fn)]
#![warn(missing_docs)]

use rquickjs_core::{qjs, ArrayBuffer, Ctx, TypedArray, Value};

/// The bytes behind a `Uint8Array`, without copying them.
///
/// Named for `u8` rather than generic over `TypedArrayItem` on purpose: the
/// engine does not export that trait, and every call site in the host wants
/// bytes, so a generic parameter would be an unfillable one.
///
/// `None` when the array is detached — the engine keeps the storage but
/// drops the association on a transfer.
pub fn typed_array_bytes<'js, 'a>(array: &'a TypedArray<'js, u8>) -> Option<&'a [u8]> {
    // SAFETY: the returned slice borrows `array` for as long as the caller
    // can hold it, so it cannot outlive the engine value. The caller is a
    // synchronous host call that does not run JavaScript while holding it,
    // which is the other half of `TypedArray::as_bytes`'s contract.
    unsafe { array.as_bytes() }
}

/// The bytes behind a value that may be an `ArrayBuffer` or a typed array.
///
/// The two are one case at the call site — an extension hands a body in
/// whichever it has — and `Object::as_typed_array` already matches an
/// `ArrayBuffer` through its `Uint8Array` view, so this is the shape
/// `host_http_respond` needs.
pub fn object_bytes<'js, 'a>(value: &'a Value<'js>) -> Option<&'a [u8]> {
    value
        .as_object()
        .and_then(|object| object.as_typed_array::<u8>())
        .and_then(typed_array_bytes)
}

/// The bytes behind an `ArrayBuffer` proper.
///
/// Kept separate from [`object_bytes`] because a caller holding an
/// `ArrayBuffer` by type has already done the classification, and going back
/// through `Value` to redo it would let a `DataView` be mistaken for one.
pub fn array_buffer_bytes<'js, 'a>(buffer: &'a ArrayBuffer<'js>) -> Option<&'a [u8]> {
    // SAFETY: same contract as `typed_array_bytes` above — the lifetime ties
    // the slice to the buffer, and the caller does not run JavaScript while
    // holding it.
    unsafe { buffer.as_bytes() }
}

/// The bytes behind a `Uint8Array`, for writing, without copying.
///
/// The writable half of [`typed_array_bytes`], and the reason this crate
/// exists at all rather than as a comment in `pi-extensions`.
///
/// # The exclusive borrow
///
/// The parameter is `&mut TypedArray` even though `TypedArray::as_raw`
/// takes `&self`, and that is the whole design decision here. The bytes
/// belong to the engine's allocation rather than to the handle, so
/// `&self` would be *true* and `&mut` is the one that has to be earned —
/// a shared reference to a handle does not license a shared reference to
/// the storage behind it, and taking `&mut` is what stops clippy's
/// `mut_from_ref` (deny by default) from being the thing that notices.
///
/// It also means the exclusivity is enforced by the type system instead of
/// by a comment: a caller cannot hold two writable views of the same array
/// at once, because holding one borrows the handle exclusively. Reaching
/// this function at all means going through `TypedArray::from_object`,
/// which takes an owned `Object` — so the caller got the handle out of a
/// value it owns rather than out of a borrow, and the two borrows cannot
/// overlap.
///
/// The lifetime is the other half. Tying the slice to `'a` means it cannot
/// outlive the engine value it came from, and `TypedArray::as_raw` returning
/// `None` for a detached buffer means a transfer is a `None` rather than a
/// dangling pointer.
pub fn typed_array_bytes_mut<'js, 'a>(array: &'a mut TypedArray<'js, u8>) -> Option<&'a mut [u8]> {
    let raw = array.as_raw()?;
    let len = raw.len();
    // SAFETY: `raw` is a non-null pointer to `len` bytes that the engine
    // owns and keeps alive for as long as `array` is alive, so the slice
    // cannot outlive the value (`'a` ties the two). The engine's documented
    // contract for `as_raw` is that the pointer holds only until JavaScript
    // next runs, and the caller is a synchronous host call that runs none
    // while the slice is held. The caller is the sole holder of these bytes
    // for the duration, as this function's docs require.
    Some(unsafe { std::slice::from_raw_parts_mut(raw.cast::<u8>().as_ptr(), len) })
}

/// The bytes behind a value that may be an `ArrayBuffer` or a typed array,
/// for writing.
///
/// Write into the bytes behind a value that may be an `ArrayBuffer` or a
/// typed array — the writable counterpart of [`object_bytes`].
///
/// # Why a closure and not a returned slice
///
/// The obvious signature — take a [`Value`], hand back `&mut [u8]` — does
/// not typecheck, and the reason it does not is the point. Getting an
/// exclusive handle means `TypedArray::from_object`, which takes an owned
/// [`rquickjs_core::Object`], so the handle is a local; a slice borrowed
/// from a local cannot be returned. A version taking `&Value` would
/// typecheck and be wrong, because a shared reference to a handle does not
/// license a shared reference to the storage behind it, which is exactly
/// what clippy's `mut_from_ref` refuses.
///
/// So the borrow is scoped to a closure instead of returned. The
/// `for<'b>` bound is what makes that a guarantee rather than a
/// convention: `R` is fixed independently of `'b`, so the closure cannot
/// smuggle the slice out in its return type. A caller cannot end up
/// holding bytes that outlive the call, because there is no way to hold
/// them at all.
///
/// The read-only twin has no such constraint — a `&[u8]` from a `&Value`
/// is a real borrow of a real lifetime — which is why the two functions
/// have different shapes rather than the same one written twice.
pub fn with_object_bytes_mut<'js, R>(
    value: Value<'js>,
    write: impl for<'b> FnOnce(&'b mut [u8]) -> R,
) -> Option<R> {
    let object = value.into_object()?;
    let mut array = TypedArray::<u8>::from_object(object).ok()?;
    let bytes = typed_array_bytes_mut(&mut array)?;
    Some(write(bytes))
}

/// The bytes behind an `ArrayBuffer` proper, for writing.
///
/// Kept apart from [`object_bytes_mut`] for the reason
/// [`array_buffer_bytes`] keeps its read-only twin apart: a caller holding
/// an `ArrayBuffer` by type has already done the classification, and
/// routing it back through `Value` would let a `DataView` be mistaken for
/// one.
///
/// `&mut` for the same reason as [`typed_array_bytes_mut`]: the engine owns
/// the storage, and the borrow has to be earned rather than inherited from
/// the handle.
pub fn array_buffer_bytes_mut<'js, 'a>(buffer: &'a mut ArrayBuffer<'js>) -> Option<&'a mut [u8]> {
    let raw = buffer.as_raw()?;
    let len = raw.len();
    // SAFETY: same three conditions as `typed_array_bytes_mut` — the slice
    // cannot outlive `buffer`, no JavaScript runs while it is held, and the
    // caller is the sole holder of the bytes.
    Some(unsafe { std::slice::from_raw_parts_mut(raw.cast::<u8>().as_ptr(), len) })
}

/// The backing `ArrayBuffer` and the window a view occupies inside it.
///
/// This is the classification node's `fs.readSync` contract needs and
/// rquickjs will not do directly. `TypedArray::<u8>::from_object` — the
/// obvious route — tests `is_typed_array::<u8>()`, which is an
/// **element-type** comparison: it accepts a `Buffer` and a `Uint8Array`
/// and refuses an `Int8Array`, a `Float64Array` and a `DataView`, all
/// three of which node reads and writes without complaint. Worse, that
/// refusal happens in the *function-argument binding* of the host import,
/// before any host code runs, so it cannot be turned into node's
/// `ERR_INVALID_ARG_TYPE` at all.
///
/// # Why the window is computed here rather than left to the caller's offset
///
/// `new Uint8Array(buffer, 4, 2)` is an ordinary thing for an extension to
/// hold, and a view that handed back its whole backing store would put
/// every read four bytes to the left of where node puts it. That is a
/// silent wrong answer rather than a failure, which is why the window is
/// narrowed to `.byteOffset` / `.byteLength` here.
///
/// `None` for anything without those three properties — which is also how
/// a bare `ArrayBuffer` is refused, matching node's
/// `Received an instance of ArrayBuffer`.
pub struct ViewWindow<'js> {
    buffer: ArrayBuffer<'js>,
    start: usize,
    len: usize,
}

impl<'js> ViewWindow<'js> {
    /// The window's bytes, shared.
    pub fn read(&self) -> Option<&[u8]> {
        let end = self.start.checked_add(self.len)?;
        array_buffer_bytes(&self.buffer)?.get(self.start..end)
    }

    /// The window's bytes, writable.
    ///
    /// `&mut self` for the reason [`array_buffer_bytes_mut`] takes one:
    /// the engine owns the storage, and an exclusive view has to be earned
    /// from an exclusive handle rather than inherited from a shared one.
    pub fn write(&mut self) -> Option<&mut [u8]> {
        let end = self.start.checked_add(self.len)?;
        array_buffer_bytes_mut(&mut self.buffer)?.get_mut(self.start..end)
    }
}

/// Classify a `Buffer` / `TypedArray` / `DataView` into its backing store
/// and the window it occupies there.
pub fn view_window<'js>(value: Value<'js>) -> Option<ViewWindow<'js>> {
    let object = value.into_object()?;
    let backing: Value = object.get("buffer").ok()?;
    let buffer = ArrayBuffer::from_object(backing.into_object()?)?;
    let offset: Value = object.get("byteOffset").ok()?;
    let length: Value = object.get("byteLength").ok()?;
    // `as_int` is an `i32`, so a window past 2 GiB reads as absent here
    // rather than as a wrong offset. That is the safe direction to be
    // wrong in, and neither shape is reachable from this host.
    let start = usize::try_from(offset.as_int()?).ok()?;
    let len = usize::try_from(length.as_int()?).ok()?;
    Some(ViewWindow { buffer, start, len })
}

/// [`view_window`] narrowed to the write, for callers that have no use for
/// the classification itself.
///
/// The `for<'b>` bound is what makes this a guarantee rather than a
/// convention: `R` is fixed independently of `'b`, so the closure cannot
/// smuggle the slice out in its return type.
pub fn with_view_bytes_mut<'js, R>(
    value: Value<'js>,
    write: impl for<'b> FnOnce(&'b mut [u8]) -> R,
) -> Option<R> {
    let mut window = view_window(value)?;
    Some(write(window.write()?))
}

/// ECMAScript `ToBoolean` for a live engine value.
///
/// The engine's own answer, not a host re-derivation of it: this is
/// `JS_ToBool`, the function `!value` compiles to, so `undefined`, `null`,
/// `false`, `+0`, `-0`, `NaN`, `0n` and `""` are falsy and **everything
/// else is truthy** — including an empty array and an empty object, which
/// are the two cases a hand-written "is it empty" check gets backwards.
///
/// # Why it needs this crate
///
/// `JS_ToBool` is declared in `rquickjs-sys` and re-exported through
/// `rquickjs_core::qjs`, but `rquickjs-core` has no safe wrapper for it,
/// and this engine has no `Value::is_truthy`. The alternative was a
/// twenty-line reimplementation in `pi-extensions`, which is the failure
/// mode this crate exists to prevent: the day the engine's falsy set grows
/// a member, the copy is the one that is wrong.
///
/// # Why it is sound
///
/// `JS_ToBool` reads the value's tag and nothing else. It allocates
/// nothing, throws nothing, and cannot run JavaScript — it does not even
/// read through `ctx`, which is why the engine's own signature takes one
/// and ignores it. A `Value` keeps its context alive for `'js`, so the
/// context pointer passed here is the one the value was created in.
pub fn value_truthy<'js>(value: &Value<'js>) -> bool {
    // SAFETY: `value.ctx()` is the context that owns `value` and outlives
    // it by `'js`, and `value.as_raw()` is that value's own tag. The call
    // cannot allocate, throw, or run JavaScript, so it cannot invalidate
    // anything `value` points at, and nothing is returned that outlives
    // the borrow.
    unsafe { qjs::JS_ToBool(value.ctx().as_raw().as_ptr(), value.as_raw()) != 0 }
}

/// Declare a module from previously serialized QuickJS bytecode.
///
/// This is the engine-boot half of the bytecode cache: parsing is the
/// dominant per-process cost of loading a large extension tree (a
/// 28-extension session re-parses the same dependency graph every
/// start), and `JS_ReadObject` with `JS_READ_OBJ_BYTECODE` restores a
/// declared module without running the parser at all. rquickjs 0.14
/// exposes the pair as [`Module::load`] / [`Module::write`]; only the
/// load side is `unsafe`, so only it lives here.
///
/// # What "safe" means for this function
///
/// `Module::load`'s own contract is "the bytes must contain valid
/// bytecode for *this engine build*" — malformed bytes are undefined
/// behaviour, not a caught error, which is why rquickjs marks it
/// `unsafe` and why this wrapper is the crate's whole point. The caller
/// satisfies the contract the same way it satisfies "this source may
/// run": the bytes come from a content-addressed file in the host's own
/// cache directory, next to the transpiled JavaScript the host already
/// writes there and evaluates. Whoever can plant a cache file can
/// already plant a script, so bytecode adds no privilege — and the
/// hash-verified name plus the engine's own `JS_READ_OBJ_BYTECODE`
/// format check catch every *corruption* path (truncation, a stale
/// entry from an older build) as a normal `Err`, which the caller
/// answers by falling back to the source.
///
/// A version mismatch between the writing and reading engine surfaces
/// as that same `Err`, so a binary upgrade invalidates its bytecode
/// cache without any explicit handshaking.
pub fn module_from_bytecode<'js>(
    ctx: &Ctx<'js>,
    bytes: &[u8],
) -> rquickjs_core::Result<rquickjs_core::Module<'js, rquickjs_core::module::Declared>> {
    // SAFETY: `bytes` are handed to the engine and read before anything
    // else runs; the returned module owns its own copy of what it needs,
    // and nothing it points at borrows `bytes` past this call. The
    // validity half of the contract is the caller's, per the trust
    // argument above.
    unsafe { rquickjs_core::Module::load(ctx.clone(), bytes) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rquickjs_core::{Context, Runtime, TypedArray, Value};

    /// Build a runtime, run `body` in a full context against a fresh
    /// `source`, and hand back whatever `body` produced.
    fn with_value<R>(source: &str, body: impl FnOnce(&Value<'_>) -> R) -> R {
        let runtime = Runtime::new().expect("runtime");
        let context = Context::full(&runtime).expect("context");
        context.with(|ctx| {
            let value: Value = ctx.eval(source).expect("evaluate");
            body(&value)
        })
    }

    /// The falsy set, spelled out, plus the two cases that catch a
    /// reimplementation.
    ///
    /// The list is not a guess: it is what `fs.cp`'s `filter` was measured
    /// against on node v24.16.0, and it is the list a host that
    /// re-derived `ToBoolean` would have to keep in sync. `[]` and `{}`
    /// are here on purpose — a hand-written `is_empty` check calls them
    /// falsy, and they are the whole reason this is a call into the
    /// engine rather than a match on the value's type.
    #[test]
    fn truthiness_is_the_engines() {
        for (source, expected) in [
            // The falsy set, complete.
            ("undefined", false),
            ("null", false),
            ("false", false),
            ("0", false),
            ("-0", false),
            ("NaN", false),
            ("0n", false),
            ("\"\"", false),
            // Everything else, including the two that look empty.
            ("true", true),
            ("1", true),
            ("-1", true),
            ("Infinity", true),
            ("1n", true),
            ("\"yes\"", true),
            ("[]", true),
            ("({})", true),
            ("new Boolean(false)", true),
            ("Object.create(null)", true),
            ("new Proxy({}, {})", true),
            ("(() => {})", true),
            ("Symbol()", true),
            ("new Uint8Array(0)", true),
        ] {
            with_value(source, |value| {
                assert_eq!(
                    value_truthy(value),
                    expected,
                    "{source} should be {}",
                    if expected { "truthy" } else { "falsy" }
                );
            });
        }
    }

    /// The read-only accessor is the baseline the writable one is judged
    /// against, and the first test is the one that makes them comparable:
    /// both views are of the *same* storage, so a write through the
    /// writable one has to be visible to a later read through the shared
    /// one. A regression that made either of them copy would fail here
    /// rather than at some call site that happened to notice.
    #[test]
    fn the_two_views_are_one_storage() {
        with_value("new Uint8Array([1, 2, 3])", |value| {
            let array = value
                .as_object()
                .and_then(|object| object.as_typed_array::<u8>())
                .expect("a Uint8Array");
            assert_eq!(typed_array_bytes(array), Some(&[1u8, 2, 3][..]));
            with_object_bytes_mut(value.clone(), |bytes| bytes[1] = 9);
            assert_eq!(typed_array_bytes(array), Some(&[1u8, 9, 3][..]));
        });
    }

    /// The property `fs.writeSync` actually depends on: bytes written from
    /// Rust land where the *engine* reads them, at the offset asked for.
    /// Asserting through a fresh engine read rather than through a second
    /// Rust view, so the claim is about JavaScript's view of the buffer.
    #[test]
    fn a_write_is_visible_to_a_later_engine_read() {
        let runtime = Runtime::new().expect("runtime");
        let context = Context::full(&runtime).expect("context");
        context.with(|ctx| {
            ctx.eval::<(), _>("globalThis.__probe = new Uint8Array([0, 0, 0, 0])")
                .expect("install");
            let value: Value = ctx.globals().get("__probe").expect("read back");
            with_object_bytes_mut(value, |bytes| {
                bytes[1] = 0x11;
                bytes[2] = 0x22;
            });
            let seen: Vec<u8> = ctx
                .eval("Array.from(globalThis.__probe)")
                .expect("read back");
            assert_eq!(seen, vec![0, 0x11, 0x22, 0]);
        });
    }

    /// `fs.readSync` and `fs.writeSync` take an `(offset, length)` window,
    /// so the accessor has to hand back the *whole* buffer and let the
    /// caller choose — it must not be the only legal extent. This is the
    /// window arithmetic a `readSync` performs, pinned here so the
    /// primitive underneath it is known to allow it.
    #[test]
    fn the_accessor_returns_the_whole_buffer_not_a_window() {
        with_value("new Uint8Array([9, 8, 7])", |value| {
            with_object_bytes_mut(value.clone(), |bytes| {
                assert_eq!(bytes.len(), 3);
                let (offset, length) = (1, 1);
                bytes[offset..offset + length].copy_from_slice(&[0xFF]);
            });
            let array = value
                .as_object()
                .and_then(|object| object.as_typed_array::<u8>())
                .expect("a Uint8Array");
            assert_eq!(typed_array_bytes(array), Some(&[9u8, 0xFF, 7][..]));
        });
    }

    /// `ArrayBuffer` is the other shape an extension may hand over, and the
    /// one `Object::as_typed_array` reaches only through a view. Both
    /// accessors have to agree that a bare `ArrayBuffer` is a buffer.
    #[test]
    fn a_bare_array_buffer_is_reachable_through_both() {
        let runtime = Runtime::new().expect("runtime");
        let context = Context::full(&runtime).expect("context");
        context.with(|ctx| {
            let value: Value = ctx.eval("new ArrayBuffer(4)").expect("buffer");
            let shared = rquickjs_core::ArrayBuffer::from_object(
                value.clone().into_object().expect("an object"),
            )
            .expect("an ArrayBuffer");
            let mut owned =
                rquickjs_core::ArrayBuffer::from_object(value.into_object().expect("an object"))
                    .expect("an ArrayBuffer");
            assert!(array_buffer_bytes(&shared).is_some());
            assert!(array_buffer_bytes_mut(&mut owned).is_some());
        });
    }

    /// `TypedArray::as_raw` returns `None` once the engine has detached the
    /// storage. Both accessors have to report that the same way rather than
    /// inventing a zero-length slice, because "no buffer" and "an empty
    /// buffer" are different answers for a `readSync` that is about to
    /// report a byte count.
    /// `TypedArray::as_raw` returns `None` once the engine has detached the
    /// storage, and both accessors have to pass that through rather than
    /// inventing a zero-length slice — "no buffer" and "an empty buffer"
    /// are different answers for a `readSync` that is about to report a
    /// byte count.
    ///
    /// The detach has to go through a *view*: `ArrayBuffer.prototype
    /// .transfer` leaves the `ArrayBuffer` handle unclassifiable (rquickjs's
    /// `ArrayBuffer::from_object` then returns `None`), so the
    /// `ArrayBuffer`-by-type accessors have no detached case to reach at
    /// all. That asymmetry is worth stating rather than leaving as a
    /// missing test.
    #[test]
    fn a_detached_buffer_is_none_on_both_sides() {
        let runtime = Runtime::new().expect("runtime");
        let context = Context::full(&runtime).expect("context");
        context.with(|ctx| {
            let value: Value = ctx
                .eval(
                    "(() => { const b = new ArrayBuffer(8);\
                     globalThis.__view = new Uint8Array(b);\
                     b.transfer(); return globalThis.__view; })()",
                )
                .expect("detach through a view");

            // The view is still classifiable — it is the storage that is
            // gone, not the object.
            let shared =
                TypedArray::<u8>::from_object(value.clone().into_object().expect("an object"))
                    .expect("still a typed array");
            let mut writable =
                TypedArray::<u8>::from_object(value.into_object().expect("an object"))
                    .expect("still a typed array");

            assert!(typed_array_bytes(&shared).is_none());
            assert!(typed_array_bytes_mut(&mut writable).is_none());
        });
    }

    /// The one value shape that must *not* be read as bytes. An
    /// array-like object has `length` and indices and no storage, and
    /// treating it as a buffer would let `fs.writeSync` write into
    /// whatever memory happened to be behind it.
    #[test]
    fn an_array_like_object_is_not_a_buffer() {
        with_value("({ length: 3, 0: 1, 1: 2, 2: 3 })", |value| {
            assert!(with_object_bytes_mut(value.clone(), |_| ()).is_none());
            assert!(object_bytes(value).is_none());
        });
    }

    /// The step every writable call site has to take: getting an *owned*
    /// typed-array handle out of a value so `&mut` is available. Pinning
    /// it here means a change to that classification is a test failure
    /// here rather than a `None` at some `fs.writeSync` call site.
    #[test]
    fn an_owned_typed_array_handle_is_reachable_from_a_value() {
        with_value("new Uint8Array([7, 7, 7])", |value| {
            let array = value
                .as_object()
                .and_then(|object| object.as_typed_array::<u8>())
                .expect("a Uint8Array");
            let mut owned =
                TypedArray::<u8>::from_object(array.as_object().clone()).expect("owned");
            // Scoped, rather than ending the borrow with `drop`: the borrow
            // of `owned` has to be over before the shared view of the same
            // storage can be read, and a block says that without a
            // statement whose only job is to release a reference.
            {
                let bytes = typed_array_bytes_mut(&mut owned).expect("storage");
                bytes[0] = 0x42;
            }
            assert_eq!(typed_array_bytes(array), Some(&[0x42u8, 7, 7][..]));
        });
    }

    /// The reason [`with_view_bytes_mut`] exists rather than a wider use of
    /// [`with_object_bytes_mut`]: node reads and writes every typed-array
    /// element type and a `DataView`, and a `u8`-only classification
    /// refuses three of the four. Each shape is exercised here through the
    /// *same* call, which is the property being claimed.
    #[test]
    fn every_shape_node_accepts_yields_a_writable_window() {
        for (label, source, expected) in [
            ("Uint8Array", "new Uint8Array([0, 0, 0, 0])", 4usize),
            ("Int8Array", "new Int8Array(4)", 4),
            ("Float64Array", "new Float64Array(4)", 32),
            ("DataView", "new DataView(new ArrayBuffer(4))", 4),
        ] {
            with_value(source, |value| {
                let len = with_view_bytes_mut(value.clone(), |bytes| {
                    assert_eq!(bytes.len(), expected, "{label} window length");
                    bytes[0] = 0xAB;
                });
                assert!(len.is_some(), "{label} produced no window");
            });
        }
    }

    /// The byte the host writes has to land where the *engine* reads it,
    /// which is the claim that matters for `fs.readSync`: a window that was
    /// merely the right length but the wrong place would still pass a
    /// length assertion.
    #[test]
    fn the_window_write_lands_where_javascript_reads_it() {
        let runtime = Runtime::new().expect("runtime");
        let context = Context::full(&runtime).expect("context");
        context.with(|ctx| {
            ctx.eval::<(), _>("globalThis.__probe = new DataView(new ArrayBuffer(2))")
                .expect("install");
            let value: Value = ctx.globals().get("__probe").expect("read back");
            with_view_bytes_mut(value, |bytes| bytes[1] = 0x7F);
            // Read it back through the engine rather than through a second
            // Rust view: the claim is about what JavaScript sees.
            let seen: u8 = ctx
                .eval::<u8, _>("__probe.getUint8(1)")
                .expect("engine read back");
            assert_eq!(seen, 0x7F);
        });
    }

    /// `new Uint8Array(buffer, 4, 2)` is a window onto the *middle* of its
    /// backing store. Handing back the whole store would put every read
    /// four bytes to the left of where node puts it, and that is a silent
    /// wrong answer rather than a refusal, so it gets its own test.
    #[test]
    fn a_view_with_a_byte_offset_is_narrowed_to_its_own_window() {
        with_value(
            "(() => { const b = new ArrayBuffer(6); new Uint8Array(b).set([1,2,3,4,5,6]); return new Uint8Array(b, 4, 2); })()",
            |value| {
                with_view_bytes_mut(value.clone(), |bytes| {
                    assert_eq!(bytes.len(), 2);
                    bytes[0] = 0xEE;
                });
            },
        );
    }

    /// A bare `ArrayBuffer` has no `.buffer` of its own, and node refuses
    /// it too (`Received an instance of ArrayBuffer`), so `None` here is
    /// the compatible answer rather than a gap.
    #[test]
    fn a_bare_array_buffer_and_a_plain_object_are_refused() {
        with_value("new ArrayBuffer(4)", |value| {
            assert!(with_view_bytes_mut(value.clone(), |b| b.len()).is_none());
        });
        with_value("({ length: 4 })", |value| {
            assert!(with_view_bytes_mut(value.clone(), |b| b.len()).is_none());
        });
    }

    /// The bytecode round trip this crate exists for: a module serialized
    /// by `Module::write` restores through `module_from_bytecode` and
    /// evaluates to the same exports, with no parser in between. Anything
    /// less and the loader's cache path would be untestable at the only
    /// level where the `unsafe` lives.
    #[test]
    fn bytecode_round_trips_through_a_second_runtime() {
        const SOURCE: &str = "export const answer = 6 * 7; export default \"ok\";";
        let bytecode = {
            let runtime = Runtime::new().expect("runtime");
            let context = Context::full(&runtime).expect("context");
            context.with(|ctx| {
                let module = rquickjs_core::Module::declare(
                    ctx.clone(),
                    "fixture".to_string(),
                    SOURCE.to_string(),
                )
                .expect("declare");
                module
                    .write(rquickjs_core::module::WriteOptions::default())
                    .expect("write bytecode")
            })
        };
        assert!(!bytecode.is_empty(), "the serializer produced nothing");

        // A fresh runtime: nothing but the bytes can bring the module back.
        let runtime = Runtime::new().expect("runtime");
        let context = Context::full(&runtime).expect("context");
        context.with(|ctx| {
            let module = module_from_bytecode(&ctx, &bytecode).expect("restore");
            // The module keeps its name through the byte encoding — the
            // loader keys the cache on it.
            let name: String = module.name().expect("module name");
            assert_eq!(name, "fixture");
            let (evaluated, promise) = module.eval().expect("evaluate");
            let namespace = evaluated.namespace().expect("module namespace");
            // `finish` drives the pending-job loop that runs the module
            // body — the same call the engine makes internally when it
            // imports a module.
            promise.finish::<()>().expect("pending jobs");
            let answer: i64 = namespace.get("answer").expect("exported answer");
            assert_eq!(
                answer, 42,
                "the restored module exports what the original did"
            );
            let default: String = namespace.get::<_, _>("default").expect("default export");
            assert_eq!(default, "ok");
        });
    }

    /// Bytes that are not this engine's bytecode must come back as `Err`,
    /// not as UB: this is the corruption path the loader falls back from,
    /// so it is the one that has to be safe to hand garbage to.
    #[test]
    fn garbage_bytes_are_an_error_not_a_crash() {
        let runtime = Runtime::new().expect("runtime");
        let context = Context::full(&runtime).expect("context");
        context.with(|ctx| {
            // A wrong-length buffer and arbitrary bytes both exercise the
            // reader's rejection rather than its happy path.
            for bytes in [
                b"not bytecode at all".as_slice(),
                &[0xff, 0xfe, 0xfd][..],
                &[],
            ] {
                assert!(
                    module_from_bytecode(&ctx, bytes).is_err(),
                    "{bytes:?} must not restore as a module"
                );
            }
        });
    }
}

/// The mechanism every "this Node-shaped value should be Rust, not a
/// JavaScript object" stage depends on, pinned as a test because four
/// module documents in `pi-extensions` were written against rquickjs 0.12.2
/// and still say it cannot be done.
///
/// # What is actually possible
///
/// `Class::instance_proto` takes **any live JavaScript object** as the
/// prototype for a Rust-backed value. It is not restricted to the prototype
/// `JsClass::prototype` would return, and it needs no constructor
/// registration: a `ClassKind::Plain` class shares the runtime's one plain
/// class id, so there is nothing to register and nothing to define. The
/// prototype object is then reachable the ordinary way — a global, a module
/// namespace, a property of anything else.
///
/// The consequences are the four facts the test below asserts, and they are
/// the whole of what `node:fs`'s `ReadStream`, `node:child_process`'s
/// `ChildProcess` and `node:http`'s `IncomingMessage` / `ServerResponse`
/// would need in order to become Rust values instead of JavaScript ones that
/// call back into Rust:
///
/// * `instanceof` the JavaScript class — true.
/// * `instanceof` every class that class extends — also true, because the
///   prototype chain is the JavaScript one, not a re-implementation of it.
/// * Prototype data properties resolve.
/// * Prototype *methods* are live and callable, so the `EventEmitter`
///   accounting stays in the one implementation of it that already exists.
///
/// # Why it was believed impossible, and what actually blocks it
///
/// The blocker is **not** an rquickjs gap. It is two lines of this
/// workspace:
///
/// * `JsClass` has `JsLifetime` as a supertrait, and `JsLifetime` can only be
///   implemented with `unsafe impl` — the trait exists precisely to let a
///   type claim a lifetime derived from a JavaScript value, and that claim
///   cannot be checked.
/// * `pi-extensions` is `#![forbid(unsafe_code)]`.
///
/// So the constraint is a property of *this crate's lint*, not of the
/// engine, and the answer is the one already established for
/// `TypedArray::as_raw`: the `unsafe impl` belongs here, in the crate whose
/// whole reason to exist is to hold it, and `pi-extensions` gets a safe
/// constructor back. That is a known, sized piece of work — one
/// `unsafe impl` per class plus a `new_instance(proto, data)` function —
/// and it is smaller than the JavaScript it would delete.
///
/// # What this test deliberately does not claim
///
/// A prototype chain is not a constructor. `EventEmitter`'s constructor never
/// runs for a Rust-backed value, so `this._events` is never initialised and
/// `emit` throws. That is a real gap and it is solvable — the Rust side can
/// initialise the fields, or the prototype method can initialise them
/// lazily — but it is solved per class, which is why this test stops at the
/// four facts above and the caller keeps the responsibility for the rest.
#[cfg(test)]
mod rust_value_over_a_javascript_prototype {
    use rquickjs_core::class::{Class, JsClass, Trace, Tracer, Writable};
    use rquickjs_core::function::Constructor;
    use rquickjs_core::{Ctx, JsLifetime, Object, Result};

    /// A Rust-backed value that should look like a Node `EventEmitter`
    /// subclass to extension code.
    struct ReadStream {
        fd: i32,
    }

    // SAFETY: `ReadStream` owns its only field, a plain `i32`. There is no
    // borrowed data and no JavaScript value in it, so `Changed<'to> = Self`
    // is the only answer the trait admits and the impl cannot be wrong. A
    // class that *does* hold a `Value` would have to be lifetime-generic
    // and forward the `'js` parameter here; this one does not need to be,
    // which is exactly why it is the smallest sound instance of the impl.
    unsafe impl<'js> JsLifetime<'js> for ReadStream {
        type Changed<'to> = ReadStream;
    }

    impl<'js> Trace<'js> for ReadStream {
        fn trace<'a>(&self, _tracer: Tracer<'a, 'js>) {}
    }

    impl<'js> JsClass<'js> for ReadStream {
        const NAME: &'static str = "ReadStream";
        type Mutable = Writable;
        fn constructor(_ctx: &Ctx<'js>) -> Result<Option<Constructor<'js>>> {
            Ok(None)
        }
    }

    #[test]
    fn a_rust_value_wears_the_javascript_prototype_chain_verbatim() {
        let runtime = rquickjs_core::Runtime::new().expect("runtime");
        let context = rquickjs_core::Context::full(&runtime).expect("context");

        context.with(|ctx| {
            ctx.eval::<(), _>(
                r#"
                globalThis.EventEmitter = class EventEmitter {
                    on(name, fn) { return this; }
                };
                globalThis.ReadStream = class ReadStream extends EventEmitter {};
                ReadStream.prototype.extra = "from-js";
            "#,
            )
            .expect("bootstrap");

            // The prototype is an ordinary JavaScript object, reached by an
            // ordinary property lookup. No registration step: a
            // `ClassKind::Plain` class shares the runtime's plain class id.
            let constructor: Object = ctx.globals().get("ReadStream").expect("constructor");
            let prototype: Object = constructor.get("prototype").expect("prototype");
            let instance =
                Class::instance_proto(ReadStream { fd: 7 }, prototype).expect("instance");

            // Rust keeps ownership of the data the JavaScript object fronts.
            assert_eq!(instance.borrow().fd, 7);

            ctx.globals().set("__stream", instance).expect("expose");

            for (expression, expected) in [
                ("String(__stream instanceof ReadStream)", "true"),
                ("String(__stream instanceof EventEmitter)", "true"),
                ("__stream.extra", "from-js"),
                ("typeof __stream.on", "function"),
            ] {
                let actual: String = ctx
                    .eval(expression)
                    .unwrap_or_else(|error| panic!("{expression} threw {error:?}"));
                assert_eq!(actual, expected, "{expression}");
            }
        });
    }
}
