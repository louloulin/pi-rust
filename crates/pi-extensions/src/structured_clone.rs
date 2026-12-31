//! `structuredClone` — the structured clone algorithm, over live values.
//!
//! # Why this is a Rust module and not a prelude snippet
//!
//! The algorithm is a graph traversal with an identity memo, a transfer
//! list and a byte-level copy per buffer — all things the host already
//! knows how to do, and none of them something that should exist a second
//! time as JavaScript. So the traversal, the memo, the error text and the
//! copies live here.
//!
//! What is *not* here is `new Map()`. `rquickjs` 0.14 can create a plain
//! object or an array, but it cannot construct an engine builtin:
//! `Constructor`'s function field is `pub(crate)` and there is no
//! `new_instance`, so `Map`, `Date`, `RegExp`, `Blob` and `DOMException`
//! cannot be built from Rust at all. The prelude therefore publishes
//! `__pi_clone_support`, a frozen table whose entries are one-line
//! constructor calls (`() => new Map()`). A constructor call is an engine
//! primitive, the same kind of thing as `Object.prototype.toString`; no
//! step of the algorithm lives on that side.
//!
//! # Measured on node v24.16.0, not read off the spec
//!
//! Every rule below was recorded from the runtime rather than inferred,
//! and most of them contradict the WebIDL text:
//!
//! * `structuredClone()` with no argument is a `TypeError` whose message
//!   nests the sentence twice: `The "The value argument must be specified"
//!   argument must be specified`.
//! * Class instances clone as **plain objects**: the prototype is lost,
//!   `instanceof` turns false, and only own enumerable string keys cross.
//!   A getter on the prototype does not block the clone; it is not read.
//! * Own accessor properties are read and become data properties, while
//!   non-enumerable and symbol-keyed properties are dropped.
//! * Sparse arrays keep their holes, and a non-index property (`a.x = 2`)
//!   does cross.
//! * `RegExp.lastIndex` resets to 0, and `Date` keeps `Invalid Date`.
//! * A typed array or `DataView` is cloned by cloning its **whole backing
//!   buffer** and rebuilding the view with the same offset and length; two
//!   views of one buffer stay two views of one clone.
//! * `transfer: [buffer]` detaches the original **even when the buffer is
//!   not in the cloned graph**, and cloning an already-detached buffer is
//!   `An ArrayBuffer is detached and could not be cloned.`
//! * A `Proxy` is never cloneable, and the message names its class
//!   (`#<Object>`).
//! * Error subclasses flatten to their nearest known constructor
//!   (`class E extends Error` → `Error`), `cause` survives only when it
//!   was present, and extra own properties are dropped.
//!
//! Two message families cover everything that cannot be cloned:
//! `… could not be cloned.` for values the serializer can describe
//! (functions, symbols, proxies, `Promise`, `WeakMap`, `WeakSet`) and
//! `Cannot clone object of unsupported type.` for the rest (`URL`,
//! `URLSearchParams`, `Headers`, `Request`, `Response`, `FormData`, …).
//! The known deviations from node are listed in §5.33.6 of the plan.

use rquickjs_core::function::{Args, Rest};
use rquickjs_core::{
    Array, ArrayBuffer, Ctx, FromJs, Function, Object, Result, String as JsString, Type,
    TypedArray, Value,
};

/// How deep the traversal may go before it reports the engine's words.
///
/// node recurses on the JavaScript stack and dies between 2,000 and 2,500
/// levels with `RangeError: Maximum call stack size exceeded`. This is not
/// that number, and it is deliberately much smaller: the traversal here is
/// Rust recursion, three frames per level, and it runs on whatever thread
/// the extension was called on — a 2 MiB thread in both a Rust test and a
/// tokio worker. A 384-level cap already overflowed that stack in a debug
/// build, and a Rust stack overflow *aborts the process* instead of
/// throwing, so a hostile payload could take the host down. 256 leaves
/// roughly an eight-kilobyte-per-level budget, and the reported failure is
/// the same `RangeError` with the same words that node gives.
const MAX_DEPTH: usize = 256;

/// The prelude's constructor table, resolved once per call.
struct Support<'js> {
    weak_map: Function<'js>,
    map: Function<'js>,
    map_set: Function<'js>,
    map_entries: Function<'js>,
    set: Function<'js>,
    set_add: Function<'js>,
    set_values: Function<'js>,
    weak_get: Function<'js>,
    weak_set: Function<'js>,
    date: Function<'js>,
    regexp: Function<'js>,
    boxed: Function<'js>,
    error: Function<'js>,
    array_buffer: Function<'js>,
    shared_array_buffer: Function<'js>,
    view: Function<'js>,
    data_view: Function<'js>,
    binary: Function<'js>,
    make_binary: Function<'js>,
    dom_exception: Function<'js>,
    type_error: Function<'js>,
    range_error: Function<'js>,
    iterable: Function<'js>,
    to_array: Function<'js>,
    to_text: Function<'js>,
    /// `Object.prototype.toString` — the classifier that reports a value's
    /// internal class, including through the proxy traps the spec sends it
    /// through.
    tag: Function<'js>,
    /// `Function.prototype.toString` — a function's own source, which is
    /// what node puts in `… could not be cloned.`
    source: Function<'js>,
    /// `Object.prototype.hasOwnProperty`, for the two error fields node
    /// copies only when the source carried them.
    own: Function<'js>,
    /// `ArrayBuffer.prototype.detached`, the only way to tell a detached
    /// buffer from a zero-length one without tripping the engine's own
    /// detached-buffer `TypeError`.
    detached: Function<'js>,
    /// V8's `Object::NoSideEffectsToMaybeString`, the word inside
    /// `… could not be cloned.` It is a prototype-chain walk and cannot be
    /// written with the `rquickjs` object API, so it lives in the prelude.
    token: Function<'js>,
}

impl<'js> Support<'js> {
    fn load(ctx: &Ctx<'js>) -> Result<Self> {
        let table: Object<'js> = ctx.globals().get("__pi_clone_support")?;
        Ok(Self {
            weak_map: table.get("weakMap")?,
            map: table.get("map")?,
            set: table.get("set")?,
            date: table.get("date")?,
            regexp: table.get("regexp")?,
            boxed: table.get("boxed")?,
            error: table.get("error")?,
            array_buffer: table.get("arrayBuffer")?,
            shared_array_buffer: table.get("sharedArrayBuffer")?,
            view: table.get("view")?,
            data_view: table.get("dataView")?,
            binary: table.get("binary")?,
            make_binary: table.get("makeBinary")?,
            dom_exception: table.get("domException")?,
            type_error: table.get("typeError")?,
            range_error: table.get("rangeError")?,
            iterable: table.get("iterable")?,
            to_array: table.get("toArray")?,
            detached: table.get("detached")?,
            own: table.get("own")?,
            map_set: prototype_method(ctx, "Map", "set")?,
            map_entries: prototype_method(ctx, "Map", "entries")?,
            set_add: prototype_method(ctx, "Set", "add")?,
            set_values: prototype_method(ctx, "Set", "values")?,
            weak_get: prototype_method(ctx, "WeakMap", "get")?,
            weak_set: prototype_method(ctx, "WeakMap", "set")?,
            to_text: ctx.globals().get("String")?,
            tag: prototype_method(ctx, "Object", "toString")?,
            source: prototype_method(ctx, "Function", "toString")?,
            token: table.get("token")?,
        })
    }
}

/// One builtin prototype method, as a value callable with an explicit
/// `this`.
fn prototype_method<'js>(ctx: &Ctx<'js>, constructor: &str, name: &str) -> Result<Function<'js>> {
    let ctor: Object<'js> = ctx.globals().get(constructor)?;
    let prototype: Object<'js> = ctor.get("prototype")?;
    prototype.get(name)
}

/// Call a JavaScript function with an explicit `this` and borrowed
/// arguments.
///
/// The explicit `this` is the reason this exists: `Function::call` passes
/// `undefined`, and every method the algorithm needs (`WeakMap.prototype.get`,
/// `Map.prototype.entries`, `Set.prototype.add`) is a `this`-sensitive
/// builtin that throws without a receiver.
fn call_js<'js>(
    ctx: &Ctx<'js>,
    function: &Function<'js>,
    this: &Value<'js>,
    args: &[Value<'js>],
) -> Result<Value<'js>> {
    let mut call = Args::new(ctx.clone(), args.len());
    call.this(this.clone())?;
    for arg in args {
        call.push_arg(arg.clone())?;
    }
    call.apply(function)
}

/// The clone in progress: the engine, the constructor table, and the two
/// identity maps.
struct Cloner<'js> {
    ctx: Ctx<'js>,
    support: Support<'js>,
    /// source object → its clone. A `WeakMap` because the only identity the
    /// engine exposes without `unsafe` is a weak key, and identity is the
    /// whole point: it is what keeps a cycle from recursing forever and
    /// what keeps two references to one object pointing at one clone.
    memo: Object<'js>,
    /// `ArrayBuffer` → `true` for the transfer list, in the same shape and
    /// for the same reason. Membership is also the duplicate check.
    transferred: Object<'js>,
    /// The transfer list in call order, so the detach pass runs after the
    /// graph is built. Detaching first would read zero bytes.
    transfers: Vec<Object<'js>>,
    depth: usize,
}

/// `structuredClone(value, options)`, as node's global of the same name.
pub(crate) fn clone_root<'js>(
    ctx: &Ctx<'js>,
    value: &Value<'js>,
    options: Option<&Value<'js>>,
) -> Result<Value<'js>> {
    let support = Support::load(ctx)?;
    let mut cloner = Cloner::new(ctx.clone(), support)?;
    cloner.read_options(options)?;
    let cloned = cloner.clone_value(value)?;
    cloner.detach_transfers();
    Ok(cloned)
}

/// The `structuredClone` global's Rust body, as a named function item.
///
/// A closure cannot express this: `rquickjs` needs the callback to be
/// generic over the context lifetime, and a closure's two argument
/// lifetimes are inferred as distinct. A generic `fn` item is
/// higher-ranked over `'js`, so it satisfies the bound.
pub(crate) fn call<'js>(ctx: Ctx<'js>, args: Rest<Value<'js>>) -> Result<Value<'js>> {
    let values = args.0;
    match values.first() {
        None => throw_missing_value(&ctx),
        Some(value) => clone_root(&ctx, value, values.get(1)),
    }
}

/// `structuredClone()` with no argument, in node's words.
///
/// The message nests the sentence twice because node builds it with
/// `ERR_MISSING_ARGS` around an already-quoted phrase, and an extension that
/// matched on the text would see the doubled form. `structuredClone(undefined)`
/// is legal and clones `undefined`; only a missing argument reaches this.
pub(crate) fn throw_missing_value<'js>(ctx: &Ctx<'js>) -> Result<Value<'js>> {
    let support = Support::load(ctx)?;
    let message = JsString::from_str(
        ctx.clone(),
        "The \"The value argument must be specified\" argument must be specified",
    )?;
    let code = JsString::from_str(ctx.clone(), "ERR_MISSING_ARGS")?;
    let args = [message.into_value(), code.into_value()];
    let undefined = Value::new_undefined(ctx.clone());
    let error = call_js(ctx, &support.type_error, &undefined, &args)?;
    Err(ctx.throw(error))
}

impl<'js> Cloner<'js> {
    fn new(ctx: Ctx<'js>, support: Support<'js>) -> Result<Self> {
        let undefined = Value::new_undefined(ctx.clone());
        let memo = call_js(&ctx, &support.weak_map, &undefined, &[])?;
        let transferred = call_js(&ctx, &support.weak_map, &undefined, &[])?;
        Ok(Self {
            ctx,
            support,
            memo: as_object(memo),
            transferred: as_object(transferred),
            transfers: Vec::new(),
            depth: 0,
        })
    }

    // -- the small plumbing ------------------------------------------------

    fn undefined(&self) -> Value<'js> {
        Value::new_undefined(self.ctx.clone())
    }

    fn js_str(&self, text: &str) -> Result<Value<'js>> {
        Ok(JsString::from_str(self.ctx.clone(), text)?.into_value())
    }

    fn js_num(&self, number: f64) -> Value<'js> {
        Value::new_float(self.ctx.clone(), number)
    }

    /// Call a helper with `this = undefined`.
    fn helper(&self, function: &Function<'js>, args: &[Value<'js>]) -> Result<Value<'js>> {
        call_js(&self.ctx, function, &self.undefined(), args)
    }

    /// A JavaScript string, as a Rust one.
    fn to_text(&self, value: &Value<'js>) -> Result<String> {
        let text: JsString = FromJs::from_js(&self.ctx, value.clone())?;
        text.to_string()
    }

    fn throw_data_clone<T>(&self, message: &str) -> Result<T> {
        let message = self.js_str(message)?;
        let name = self.js_str("DataCloneError")?;
        let error = self.helper(&self.support.dom_exception, &[message, name])?;
        Err(self.ctx.throw(error))
    }

    fn throw_type<T>(&self, message: &str, code: &str) -> Result<T> {
        let message = self.js_str(message)?;
        let code = self.js_str(code)?;
        let error = self.helper(&self.support.type_error, &[message, code])?;
        Err(self.ctx.throw(error))
    }

    fn throw_range<T>(&self, message: &str) -> Result<T> {
        let message = self.js_str(message)?;
        let error = self.helper(&self.support.range_error, &[message])?;
        Err(self.ctx.throw(error))
    }

    // -- identity ----------------------------------------------------------

    fn memo_get(&self, source: &Object<'js>) -> Result<Option<Value<'js>>> {
        let args = [Value::from(source.clone())];
        let hit = call_js(
            &self.ctx,
            &self.support.weak_get,
            &Value::from(self.memo.clone()),
            &args,
        )?;
        Ok(if hit.is_undefined() { None } else { Some(hit) })
    }

    fn memo_set(&self, source: &Object<'js>, clone: &Value<'js>) -> Result<()> {
        let args = [Value::from(source.clone()), clone.clone()];
        call_js(
            &self.ctx,
            &self.support.weak_set,
            &Value::from(self.memo.clone()),
            &args,
        )?;
        Ok(())
    }

    fn is_transferred(&self, buffer: &Object<'js>) -> Result<bool> {
        let args = [Value::from(buffer.clone())];
        let hit = call_js(
            &self.ctx,
            &self.support.weak_get,
            &Value::from(self.transferred.clone()),
            &args,
        )?;
        Ok(!hit.is_undefined())
    }

    fn mark_transferred(&self, buffer: &Object<'js>) -> Result<()> {
        let args = [
            Value::from(buffer.clone()),
            Value::new_bool(self.ctx.clone(), true),
        ];
        call_js(
            &self.ctx,
            &self.support.weak_set,
            &Value::from(self.transferred.clone()),
            &args,
        )?;
        Ok(())
    }

    fn detach_transfers(&mut self) {
        for buffer in self.transfers.drain(..) {
            if let Some(mut buffer) = ArrayBuffer::from_object(buffer) {
                buffer.detach();
            }
        }
    }

    // -- options -----------------------------------------------------------

    /// Read `{transfer}`, in node's order and with node's three errors.
    ///
    /// The order matters: a bad options object is rejected before the value
    /// is touched, a non-sequence `transfer` before any element is looked
    /// at, and a bad element before the graph is walked, so a caller that
    /// passes both a bad transfer list and a cycle sees the transfer error.
    fn read_options(&mut self, options: Option<&Value<'js>>) -> Result<()> {
        let Some(options) = options else {
            return Ok(());
        };
        if options.is_undefined() || options.is_null() {
            return Ok(());
        }
        let Some(container) = options.as_object().cloned() else {
            return self.throw_type(
                "Failed to execute 'structuredClone': Options cannot be converted to a dictionary",
                "ERR_INVALID_ARG_TYPE",
            );
        };
        let transfer: Value<'js> = container.get("transfer")?;
        // Only `undefined` means "no transfer list" here. node refuses a
        // `null` one with the same sequence error it uses for a string or a
        // number, so `null` has to reach the sequence check below.
        if transfer.is_undefined() {
            return Ok(());
        }
        // A string is iterable and still refused, so the check is node's
        // "can this be converted to a sequence" and not "does it have an
        // iterator" — but a `Map` passes, which is the case the two
        // questions answer differently.
        let args = [transfer.clone()];
        let iterable = self.helper(&self.support.iterable, &args)?;
        if !FromJs::from_js(&self.ctx, iterable)? {
            return self.throw_type(
                "Failed to execute 'structuredClone': transfer in Options can not be converted to sequence.",
                "ERR_INVALID_ARG_TYPE",
            );
        }
        let list: Array<'js> =
            FromJs::from_js(&self.ctx, self.helper(&self.support.to_array, &args)?)?;
        for index in 0..list.len() {
            let element: Value<'js> = list.get(index)?;
            let Some(object) = element.as_object().cloned() else {
                return self.throw_type("Value is not an object", "ERR_INVALID_ARG_TYPE");
            };
            // Not `Object::is_array_buffer`: the engine answers `true` for
            // a `SharedArrayBuffer` too, and node refuses one. The tag is
            // what separates them, and it also avoids the engine call
            // raising (and leaving pending) a `TypeErrorInvalidClass` for
            // an element that is neither.
            if self.tag_of(&element)? != "[object ArrayBuffer]" {
                return self.throw_data_clone("Found invalid value in transferList.");
            }
            if self.is_transferred(&object)? {
                return self.throw_data_clone("Transfer list contains duplicate ArrayBuffer");
            }
            self.mark_transferred(&object)?;
            self.transfers.push(object);
        }
        Ok(())
    }

    // -- the traversal -----------------------------------------------------

    fn clone_value(&mut self, value: &Value<'js>) -> Result<Value<'js>> {
        match value.type_of() {
            Type::Uninitialized
            | Type::Undefined
            | Type::Null
            | Type::Bool
            | Type::Int
            | Type::Float
            | Type::String
            | Type::BigInt
            | Type::Module => Ok(value.clone()),
            Type::Symbol => {
                let args = [value.clone()];
                let text = self.helper(&self.support.to_text, &args)?;
                let text = self.to_text(&text)?;
                self.throw_data_clone(&format!("{} could not be cloned.", text))
            }
            Type::Function | Type::Constructor => {
                let source = call_js(&self.ctx, &self.support.source, value, &[])?;
                let source = self.to_text(&source)?;
                self.throw_data_clone(&format!("{} could not be cloned.", source))
            }
            _ => self.clone_object(value),
        }
    }

    fn clone_object(&mut self, value: &Value<'js>) -> Result<Value<'js>> {
        let Some(object) = value.as_object().cloned() else {
            return Ok(value.clone());
        };
        if self.depth >= MAX_DEPTH {
            return self.throw_range("Maximum call stack size exceeded");
        }
        // Proxies come first because `is_array()` answers `true` for a
        // proxy whose target is an array, so the array arm would swallow
        // it and clone the target instead of refusing.
        if value.is_proxy() {
            let token = self.token_of(value)?;
            return self.throw_data_clone(&format!("{} could not be cloned.", token));
        }
        if let Some(hit) = self.memo_get(&object)? {
            return Ok(hit);
        }
        let tag = self.tag_of(value)?;
        match tag.as_str() {
            "[object Array]" => self.clone_array(&object),
            "[object Object]" => self.clone_plain(&object),
            "[object Map]" => self.clone_map(&object),
            "[object Set]" => self.clone_set(&object),
            "[object Date]" => self.clone_date(&object),
            "[object RegExp]" => self.clone_regexp(&object),
            "[object ArrayBuffer]" => self.clone_array_buffer(&object),
            "[object SharedArrayBuffer]" => self.clone_shared_array_buffer(&object),
            "[object DataView]" => self.clone_view(&object, &tag),
            "[object Number]" | "[object String]" | "[object Boolean]" | "[object BigInt]" => {
                let args = [value.clone()];
                let clone = self.helper(&self.support.boxed, &args)?;
                self.memo_set(&object, &clone)?;
                Ok(clone)
            }
            "[object Blob]" | "[object File]" => self.clone_binary(&object),
            "[object DOMException]" => self.clone_dom_exception(&object),
            // A boxed `Symbol` is not cloneable either; node reports it as
            // `[object Symbol]`, which is the same token path.
            "[object Symbol]" | "[object WeakMap]" | "[object WeakSet]" | "[object Promise]" => {
                let token = self.token_of(value)?;
                self.throw_data_clone(&format!("{} could not be cloned.", token))
            }
            _ if value.is_error() => self.clone_error(&object),
            _ if is_typed_array(&tag) => self.clone_view(&object, &tag),
            _ => self.throw_data_clone("Cannot clone object of unsupported type."),
        }
    }

    fn tag_of(&self, value: &Value<'js>) -> Result<String> {
        let tag = call_js(&self.ctx, &self.support.tag, value, &[])?;
        self.to_text(&tag)
    }

    /// The word V8 puts in `… could not be cloned.`
    fn token_of(&self, value: &Value<'js>) -> Result<String> {
        let args = [value.clone()];
        let token = self.helper(&self.support.token, &args)?;
        self.to_text(&token)
    }

    fn clone_plain(&mut self, object: &Object<'js>) -> Result<Value<'js>> {
        let clone = Object::new(self.ctx.clone())?;
        self.memo_set(object, &Value::from(clone.clone()))?;
        self.depth += 1;
        for entry in object.props::<String, Value<'js>>() {
            let (key, value) = entry?;
            let cloned = self.clone_value(&value)?;
            Object::set(&clone, key, cloned)?;
        }
        self.depth -= 1;
        Ok(clone.into_value())
    }

    fn clone_array(&mut self, object: &Object<'js>) -> Result<Value<'js>> {
        let clone = Array::new(self.ctx.clone())?;
        self.memo_set(object, &Value::from(clone.clone()))?;
        self.depth += 1;
        for entry in object.props::<String, Value<'js>>() {
            let (key, value) = entry?;
            let cloned = self.clone_value(&value)?;
            Object::set(&clone, key, cloned)?;
        }
        self.depth -= 1;
        // Last, because it is what preserves trailing holes: filling the
        // present indices already grew `length` to the highest one, and
        // assigning the original length restores the rest.
        let length: usize = object.get("length")?;
        Object::set(&clone, "length", length)?;
        Ok(clone.into_value())
    }

    fn clone_map(&mut self, object: &Object<'js>) -> Result<Value<'js>> {
        let clone = self.helper(&self.support.map, &[])?;
        let clone = as_object(clone);
        self.memo_set(object, &Value::from(clone.clone()))?;
        self.depth += 1;
        for pair in self.iterate(object, &self.support.map_entries)? {
            let pair = as_object(pair);
            let key: Value<'js> = pair.get(0u32)?;
            let value: Value<'js> = pair.get(1u32)?;
            let key = self.clone_value(&key)?;
            let value = self.clone_value(&value)?;
            let args = [key, value];
            call_js(
                &self.ctx,
                &self.support.map_set,
                &Value::from(clone.clone()),
                &args,
            )?;
        }
        self.depth -= 1;
        Ok(clone.into_value())
    }

    fn clone_set(&mut self, object: &Object<'js>) -> Result<Value<'js>> {
        let clone = self.helper(&self.support.set, &[])?;
        let clone = as_object(clone);
        self.memo_set(object, &Value::from(clone.clone()))?;
        self.depth += 1;
        for value in self.iterate(object, &self.support.set_values)? {
            let value = self.clone_value(&value)?;
            let args = [value];
            call_js(
                &self.ctx,
                &self.support.set_add,
                &Value::from(clone.clone()),
                &args,
            )?;
        }
        self.depth -= 1;
        Ok(clone.into_value())
    }

    /// Drain a `Map`/`Set` iterator from Rust, one `next()` at a time.
    ///
    /// No callback runs inside the loop, so a getter that throws while the
    /// graph is being walked cannot re-enter this function with `self`
    /// half-mutated; the error simply unwinds.
    fn iterate(&self, object: &Object<'js>, method: &Function<'js>) -> Result<Vec<Value<'js>>> {
        let iterator = call_js(&self.ctx, method, &Value::from(object.clone()), &[])?;
        let Some(iterator) = iterator.as_object().cloned() else {
            return Ok(Vec::new());
        };
        let next: Function<'js> = iterator.get("next")?;
        let mut steps = Vec::new();
        loop {
            let step = call_js(&self.ctx, &next, &Value::from(iterator.clone()), &[])?;
            let Some(step) = step.as_object() else {
                return Ok(steps);
            };
            let done: bool = step.get("done")?;
            if done {
                return Ok(steps);
            }
            steps.push(step.get("value")?);
        }
    }

    fn clone_date(&mut self, object: &Object<'js>) -> Result<Value<'js>> {
        let get_time: Function<'js> = object.get("getTime")?;
        let millis = call_js(&self.ctx, &get_time, &Value::from(object.clone()), &[])?;
        let clone = self.helper(&self.support.date, &[millis])?;
        self.memo_set(object, &clone)?;
        Ok(clone)
    }

    fn clone_regexp(&mut self, object: &Object<'js>) -> Result<Value<'js>> {
        let source: Value<'js> = object.get("source")?;
        let flags: Value<'js> = object.get("flags")?;
        let args = [source, flags];
        let clone = self.helper(&self.support.regexp, &args)?;
        self.memo_set(object, &clone)?;
        Ok(clone)
    }

    fn clone_array_buffer(&mut self, object: &Object<'js>) -> Result<Value<'js>> {
        // `detached` is asked first because the engine's own
        // `Object::as_array_buffer` calls `JS_GetArrayBuffer`, which raises
        // for a detached buffer rather than answering. Asking it second
        // would also leave that `TypeError` pending behind our own error.
        if self.is_detached(object)? {
            return self.throw_data_clone("An ArrayBuffer is detached and could not be cloned.");
        }
        let bytes = object
            .as_array_buffer()
            .and_then(pi_extensions_ffi::array_buffer_bytes)
            .map(<[u8]>::to_vec)
            .unwrap_or_default();
        let args = [self.js_u8(&bytes)?];
        let clone = self.helper(&self.support.array_buffer, &args)?;
        self.memo_set(object, &clone)?;
        Ok(clone)
    }

    fn clone_shared_array_buffer(&mut self, object: &Object<'js>) -> Result<Value<'js>> {
        let bytes = self.shared_array_buffer_bytes(object)?;
        let args = [self.js_u8(&bytes)?];
        let clone = self.helper(&self.support.shared_array_buffer, &args)?;
        self.memo_set(object, &clone)?;
        Ok(clone)
    }

    /// Whether an `ArrayBuffer` has been detached by a transfer.
    fn is_detached(&self, object: &Object<'js>) -> Result<bool> {
        let args = [Value::from(object.clone())];
        let detached = self.helper(&self.support.detached, &args)?;
        FromJs::from_js(&self.ctx, detached)
    }

    fn clone_view(&mut self, object: &Object<'js>, tag: &str) -> Result<Value<'js>> {
        let buffer: Value<'js> = object.get("buffer")?;
        let byte_offset: f64 = object.get("byteOffset")?;
        let byte_length: f64 = object.get("byteLength")?;
        // Cloning the backing buffer by the memo is what keeps two views of
        // one buffer two views of one clone.
        let cloned_buffer = self.clone_value(&buffer)?;
        let clone = if tag == "[object DataView]" {
            let args = [
                cloned_buffer,
                self.js_num(byte_offset),
                self.js_num(byte_length),
            ];
            self.helper(&self.support.data_view, &args)?
        } else {
            // The third argument of a typed-array constructor is a count of
            // *elements*, not bytes, so it has to come from `length`.
            let length: f64 = object.get("length")?;
            let name = self.js_str(tag_name(tag))?;
            let args = [
                name,
                cloned_buffer,
                self.js_num(byte_offset),
                self.js_num(length),
            ];
            self.helper(&self.support.view, &args)?
        };
        self.memo_set(object, &clone)?;
        Ok(clone)
    }

    fn clone_binary(&mut self, object: &Object<'js>) -> Result<Value<'js>> {
        let args = [Value::from(object.clone())];
        let info = as_object(self.helper(&self.support.binary, &args)?);
        let bytes: Value<'js> = info.get("bytes")?;
        let mime: String = info.get("type")?;
        let name: Value<'js> = info.get("name")?;
        let last_modified: Value<'js> = info.get("lastModified")?;
        let kind = if name.is_null() { "blob" } else { "file" };
        let kind = self.js_str(kind)?;
        let mime = self.js_str(&mime)?;
        let args = [kind, bytes, mime, name, last_modified];
        let clone = self.helper(&self.support.make_binary, &args)?;
        self.memo_set(object, &clone)?;
        Ok(clone)
    }

    fn clone_dom_exception(&mut self, object: &Object<'js>) -> Result<Value<'js>> {
        let message: String = object.get("message")?;
        let name: String = object.get("name")?;
        let name = self.js_str(&name)?;
        let message = self.js_str(&message)?;
        let args = [message, name];
        let clone = self.helper(&self.support.dom_exception, &args)?;
        self.memo_set(object, &clone)?;
        Ok(clone)
    }

    fn clone_error(&mut self, object: &Object<'js>) -> Result<Value<'js>> {
        let name: JsString = object.get("name")?;
        let name = name.to_string()?;
        // Only an **own** `message` crosses. `Error.prototype.message` is
        // `""`, so a prototype-chain read would copy a field node's clone
        // does not have.
        let message = if self.has_own(object, "message")? {
            let text: JsString = object.get("message")?;
            Some(self.js_str(&text.to_string()?)?)
        } else {
            None
        };
        let stack: Value<'js> = object.get("stack")?;
        let has_cause = self.has_own(object, "cause")?;
        let cause = if has_cause {
            let cause: Value<'js> = object.get("cause")?;
            self.clone_value(&cause)?
        } else {
            self.undefined()
        };
        let name = self.js_str(&name)?;
        let args = [
            name,
            message.unwrap_or_else(|| self.undefined()),
            stack,
            Value::new_bool(self.ctx.clone(), has_cause),
            cause,
        ];
        let clone = self.helper(&self.support.error, &args)?;
        self.memo_set(object, &clone)?;
        Ok(clone)
    }

    /// `Object.prototype.hasOwnProperty`, which is the only way to ask the
    /// question without also seeing the prototype chain.
    fn has_own(&self, object: &Object<'js>, key: &str) -> Result<bool> {
        let args = [Value::from(object.clone()), self.js_str(key)?];
        let hit = self.helper(&self.support.own, &args)?;
        FromJs::from_js(&self.ctx, hit)
    }

    /// The bytes behind a `SharedArrayBuffer`.
    ///
    /// A `SharedArrayBuffer` has no `ArrayBuffer` handle in the engine's
    /// model, and unlike an `ArrayBuffer` it cannot be detached, so its
    /// bytes are only reachable through a `Uint8Array` view.
    fn shared_array_buffer_bytes(&self, object: &Object<'js>) -> Result<Vec<u8>> {
        let length: f64 = object.get("byteLength")?;
        if length == 0.0 {
            return Ok(Vec::new());
        }
        let args = [
            self.js_str("Uint8Array")?,
            Value::from(object.clone()),
            self.js_num(0.0),
            self.js_num(length),
        ];
        let view = self.helper(&self.support.view, &args)?;
        Ok(view
            .as_object()
            .and_then(|view| view.as_typed_array::<u8>())
            .and_then(pi_extensions_ffi::typed_array_bytes)
            .map(|bytes| bytes.to_vec())
            .unwrap_or_default())
    }

    fn js_u8(&self, bytes: &[u8]) -> Result<Value<'js>> {
        Ok(TypedArray::new_copy(self.ctx.clone(), bytes)?.into_value())
    }
}

/// The name inside an `Object.prototype.toString` tag.
fn tag_name(tag: &str) -> &str {
    tag.strip_prefix("[object ")
        .and_then(|name| name.strip_suffix(']'))
        .unwrap_or(tag)
}

/// The twelve typed-array tags, plus `DataView`.
fn is_typed_array(tag: &str) -> bool {
    matches!(
        tag,
        "[object Uint8Array]"
            | "[object Uint8ClampedArray]"
            | "[object Int8Array]"
            | "[object Uint16Array]"
            | "[object Int16Array]"
            | "[object Uint32Array]"
            | "[object Int32Array]"
            | "[object BigUint64Array]"
            | "[object BigInt64Array]"
            | "[object Float32Array]"
            | "[object Float64Array]"
    )
}

/// A helper that must return an object: the table's entries are all
/// constructors, so anything else is a broken prelude rather than a value
/// this algorithm can work with.
fn as_object<'js>(value: Value<'js>) -> Object<'js> {
    value
        .into_object()
        .expect("the structured clone constructor table returns objects")
}

#[cfg(test)]
mod tests {
    use super::{is_typed_array, tag_name};

    #[test]
    fn tags_split_into_names() {
        assert_eq!(tag_name("[object Uint8Array]"), "Uint8Array");
        assert_eq!(tag_name("[object Object]"), "Object");
        assert_eq!(tag_name("nonsense"), "nonsense");
    }

    #[test]
    fn typed_array_tags_are_exactly_the_engine_ones() {
        assert!(is_typed_array("[object Float64Array]"));
        assert!(is_typed_array("[object BigInt64Array]"));
        assert!(is_typed_array("[object Uint8ClampedArray]"));
        assert!(!is_typed_array("[object DataView]"));
        assert!(!is_typed_array("[object Array]"));
        assert!(!is_typed_array("[object ArrayBuffer]"));
    }
}
