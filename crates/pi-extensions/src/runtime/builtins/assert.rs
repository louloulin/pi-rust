//! `node:assert` — the assertion surface, with the diff engine in Rust.
//!
//! # What is Rust here, and why
//!
//! The plan says "assert's deep comparison must be in Rust". Half of that
//! survives contact with the engine and half does not, and the split is
//! worth stating precisely because it is the same line `node:util` drew.
//!
//! **Rust owns the message pipeline.** Everything from "two inspected
//! strings" to "the exact text of the `AssertionError`" is pure string work
//! with no live values in it: Myers' shortest-edit-script search, the
//! unified-diff renderer with its five-line collapse rule, the "is this
//! simple enough to print inline" decision, the caret indicator, the
//! `kReadableOperator` table, the `...` elision, and the `Skipped lines`
//! suffix. That is [`diff::error_diff`] and [`diff::myers_diff`] below — a
//! port of Node v24.16.0's `lib/internal/assert/myers_diff.js` and the
//! `createErrDiff` / `getStackedDiff` / `getSimpleDiff` /
//! `getColoredMyersDiff` family from `lib/internal/assert/assertion_error.js`.
//! It crosses the bridge as one op with one string in and one string out,
//! because that is exactly its shape.
//!
//! **The comparators stay in the fragment**, and that is a measured
//! decision rather than a preference.
//! `lib/internal/util/comparisons.js` is 1,046 lines and depends on
//! `Object.getOwnPropertyDescriptor` (for symbol enumerability),
//! `Reflect.ownKeys`, the `Map` / `Set` iterator protocol,
//! `Date.prototype.getTime`, `ArrayBuffer.isView` and `TypedArray` element
//! access. `rquickjs-core` 0.14 still exposes **none** of those as typed
//! values: there is no `get_own_property_descriptor`, no `as_map`, no
//! `as_set`, no `as_date`, no `as_regexp`. Every one of them has to be
//! reached by calling back into JavaScript, so a Rust port would spend five
//! to eight engine round-trips *per node* to re-derive what the engine
//! already knows natively — a three-level object with five keys would cost
//! roughly forty crossings. The port would be more code than the JavaScript
//! it replaces, slower, and coupled to a dozen JavaScript builtins *by
//! name*. That is the opposite of the cohesion this plan is for, so the
//! comparators live in `runtime/assert-module.js` with the reason recorded
//! at the top of that file.
//!
//! # The one thing that does cross as a live value
//!
//! `runtime/assert-module.js` still needs `util.inspect` on the *values*
//! being compared, and that already works: `inspect` is Rust-owned and is
//! reached through `__pi_virtual_modules["node:util"]`. So the pipeline is
//!
//! ```text
//!   JS   actual / expected             live values, stay in the fragment
//!   JS   inspectValue()                -> two strings
//!   op   assert.errDiff                -> one string        <- this file
//!   JS   new AssertionError({ message })
//! ```
//!
//! # What the op interface looks like, and why it is shaped this way
//!
//! [`diff::error_diff`] needs four facts the Rust side cannot see, because
//! they are properties of the *values* rather than of their inspected text:
//! whether each side is an object (`checkCommaDisparity`), whether each side
//! is a string (`getStackedDiff`'s indicator and the quote accounting in
//! `getSimpleDiff`), and — for `strictEqual` on two objects — that the
//! operator should be rewritten to `strictEqualObject`. Passing them as two
//! small tags keeps the op total and explicit rather than making Rust guess,
//! and it keeps the fragment from having to restate any formatting rule to
//! work around a missing argument.
//!
//! `hasColors` is an argument rather than a constant because Node reads it
//! from `process.stderr.isTTY`, and this host has no such thing: extension
//! output goes to the TUI log, never to a terminal the diff could paint.
//! The recorded baseline (`tests/fixtures/assert_node.json`) was produced
//! with Node's stdout piped to a file, so `hasColors` was `false` there too,
//! and the two agree for the same reason rather than by coincidence.

use super::VirtualModule;

/// The module this file implements. `node:assert/strict` is the same
/// module object reached under a second specifier, so it is registered
/// separately below and shares the export list — Node's two modules have
/// the same twenty-two names.
pub(crate) const MODULE: VirtualModule = VirtualModule {
    specifier: "node:assert",
    aliases: &["assert"],
    exports: EXPORTS,
    install_script: INSTALL_SCRIPT,
};

/// `node:assert/strict`.
///
/// Node ships this as a distinct module rather than an alias because
/// `assert.strict` and `import "node:assert/strict"` are *the same object*
/// and extensions rely on that identity (`assert.strict === strict`).
/// Registering it as its own [`VirtualModule`] with the same script and the
/// same export list is what makes the identity hold.
pub(crate) const STRICT_MODULE: VirtualModule = VirtualModule {
    specifier: "node:assert/strict",
    aliases: &["assert/strict"],
    exports: EXPORTS,
    install_script: INSTALL_SCRIPT,
};

/// Every name the module publishes.
///
/// Verbatim `Object.keys(require("node:assert"))` on Node v24.16.0,
/// recorded in `tests/fixtures/assert_node.json`'s `shape.keys` and
/// asserted against by `the_export_list_is_nodes` in
/// `tests/assert_module.rs`. `default` is excluded for the same reason it is
/// in `node:util`: the host declares its own when it builds the ESM facade,
/// and Node's `Object.keys` does not report it either.
///
/// The prelude published nineteen of these. The three it was missing are the
/// reason the export list is a compatibility surface rather than a summary:
/// `partialDeepStrictEqual` is a whole comparison mode (Node's
/// `isPartialStrictEqual`, which matches a *subset* of `expected` against
/// `actual`), `CallTracker` is the `assert.fn` target, and `Assert` is the
/// class `new Assert(fn)` is. Each was a **link-time** `SyntaxError` for any
/// extension that imported it, not a silent `undefined`.
pub(crate) const EXPORTS: &[&str] = &[
    "AssertionError",
    "CallTracker",
    "ok",
    "fail",
    "equal",
    "notEqual",
    "deepEqual",
    "notDeepEqual",
    "deepStrictEqual",
    "notDeepStrictEqual",
    "strictEqual",
    "notStrictEqual",
    "partialDeepStrictEqual",
    "match",
    "doesNotMatch",
    "throws",
    "rejects",
    "doesNotThrow",
    "doesNotReject",
    "ifError",
    "strict",
    "Assert",
];

/// The install script, wrapped in the IIFE the fragment expects.
///
/// `node-errors.js` is spliced in ahead of it rather than after it so the
/// validators below the fragment's own header can call `describe` and
/// `invalidArgType` without the fragment having to know they exist — the same
/// arrangement `crypto.rs` and `zlib.rs` use, and the reason two install
/// scripts can both carry the file without colliding: it defines no globals.
const INSTALL_SCRIPT: &str = concat!(
    "(() => {\n",
    include_str!("../../../runtime/node-errors.js"),
    // The fragment closes the IIFE it was spliced into, so nothing is
    // appended here.
    include_str!("../../../runtime/assert-module.js"),
);

/// The diff engine: a port of Node's `myers_diff.js` and the `createErrDiff`
/// family from `assertion_error.js`.
///
/// Both are pure string functions — two arrays of lines in, a rendered diff
/// out — which is why they are here rather than in the fragment. They are
/// also the part of `assert` with nothing to do with JavaScript values,
/// which is the same test every other module in this directory is held to.
///
/// # The three things that are easy to get subtly wrong
///
/// * **`checkComma_disparity`.** In `backtrack`, a `NOP` takes its text from
///   `expected` rather than `actual` when the two lines differ only by a
///   trailing comma. Without it, comparing `{ a: 1 }` with `{ a: 1, }`
///   renders a spurious `-`/`+` pair for a difference that is not there.
/// * **The result is reversed.** `backtrack` walks the trace backwards and
///   pushes as it goes, so the natural reading order is `diff[length - 1]`
///   down to `diff[0]`. Iterating forwards renders the diff inside out.
/// * **The collapse is off by one on purpose.** `print_myers_diff` replaces
///   a run of more than [`NOP_LINES_TO_COLLAPSE`] unchanged lines with
///   `...`, but it still prints the first line *after* the run, and for a
///   run of exactly six or seven it prints two. The `nop_count == 6` and
///   `== 7` arms are not redundant cases; they are the shapes that would
///   otherwise print nothing at all.
///
/// # Why this is a port and not `similar`
///
/// Myers' O(ND) shortest-edit-script search has a crate — `similar`, and it
/// is not even an awkward dependency: version 2.7.0 declares
/// `rust-version = "1.60"`, its default `text` feature pulls in **no**
/// required dependencies, and it resolves from this workspace's offline
/// registry. The general rule in this crate is "if a crate can do it, use
/// the crate", and on paper this is the clearest candidate left in the
/// directory. It was measured and it does not work, for a reason worth
/// writing down so the next reader does not spend the same afternoon.
///
/// Both searches are minimal — same edit distance, same number of
/// operations. They choose differently *among the minimal scripts*, and
/// which one you get is not a detail: it is the text of the
/// `AssertionError` an extension prints. The smallest counterexample is two
/// lines against four, with a single character that appears twice:
///
/// ```text
/// actual   ["c", "a"]
/// expected ["b", "c", "b", "c"]
/// ```
///
/// Node v24.16.0, run directly:
///
/// ```text
///   [
/// -   'b',
///      'c',
/// +   'a'
/// -   'b',
/// -   'c'
///   ]
/// ```
///
/// `similar` on the same pair keeps the *first* `'c'` instead of the
/// second and prints `+ 'a'` first. Both are one insert and three deletes.
/// A differential sweep over 80,000 small line pairs (a fixed LCG, an
/// alphabet of seven strings, lengths 0–6, with the comma rule both off and
/// on) put the two op streams out of step on **13,382 of them — 16.7%**.
/// The first mismatch in the sweep is the four-line example above.
///
/// So the constraint is not "Myers is hard", it is "this *variant* of
/// Myers is an output contract". That is the same shape as the base64
/// leniency in [`crate::runtime::builtins::buffer`]: the algorithm is
/// off-the-shelf, and the dialect is the part that cannot be delegated.
/// A tie-breaking knob would not help either — there is no
/// `similar` configuration that selects node's diagonal preference.
pub(crate) mod diff {
    /// How many unchanged lines survive before the renderer replaces the
    /// rest with `...`.
    const NOP_LINES_TO_COLLAPSE: usize = 5;

    const DELETE: i64 = -1;
    const NOP: i64 = 0;
    const INSERT: i64 = 1;

    /// The SGR codes the renderer uses.
    ///
    /// Node reads these from `internal/util/colors`, which is the same
    /// palette `node:util`'s `styleText` uses and which `builtins::util`
    /// already owns. The five names are duplicated rather than imported
    /// because that module's table is private to it, and a five-entry
    /// cross-module dependency for four numbers is worse than the
    /// duplication — the codes are frozen by Node's ANSI standard, not by
    /// anything that module could change.
    pub(crate) struct Colors {
        /// Node's `colors.hasColors`. Two renderers read it to pick a marker:
        /// a partial diff prefixes tolerated lines with a space when colour is
        /// on and with `+` when it is off, and the partial header drops the
        /// `+ ` prefix when colour is on.
        pub(crate) has_colors: bool,
        pub(crate) green: &'static str,
        pub(crate) red: &'static str,
        pub(crate) white: &'static str,
        pub(crate) blue: &'static str,
        pub(crate) gray: &'static str,
    }

    /// Node's `colors.*` for a given `hasColors`.
    ///
    /// With colour off every code is empty, which is why the recorded
    /// baseline is plain text. `colors.white` is deliberately *not* `reset`:
    /// Node uses `white` (SGR 37) where a terminal is needed to tell it from
    /// the default, and a diff painted for a terminal that is not there is
    /// worse than one painted plainly.
    pub(crate) fn colors(has_colors: bool) -> Colors {
        if has_colors {
            Colors {
                has_colors: true,
                green: "\u{1b}[32m",
                red: "\u{1b}[31m",
                white: "\u{1b}[37m",
                blue: "\u{1b}[34m",
                gray: "\u{1b}[90m",
            }
        } else {
            Colors {
                has_colors: false,
                green: "",
                red: "",
                white: "",
                blue: "",
                gray: "",
            }
        }
    }

    /// Whether two lines count as "the same" for diff purposes.
    fn are_lines_equal(actual: &str, expected: &str, check_comma_disparity: bool) -> bool {
        if actual == expected {
            return true;
        }
        if check_comma_disparity {
            return format!("{actual},") == expected || actual == format!("{expected},");
        }
        false
    }

    /// `v[offset - 1]` as Node reads it.
    ///
    /// Node's `v` is a preallocated `Int32Array` and the search indexes it one
    /// past each end on the first and last diagonal. JavaScript answers
    /// `undefined` there and every comparison against `undefined` is `false`;
    /// Rust would abort the process on the same index. The whole family below
    /// exists so that difference is written down once instead of being a panic
    /// three months later.
    fn previous_offset(v: &[i64], offset: usize) -> Option<i64> {
        offset
            .checked_sub(1)
            .and_then(|index| v.get(index))
            .copied()
    }

    /// `v[offset + 1]`, with the same `undefined`-past-the-end rule.
    fn next_offset(v: &[i64], offset: usize) -> Option<i64> {
        v.get(offset + 1).copied()
    }

    /// JavaScript's `a < b` when either side may be `undefined`.
    fn option_less(left: Option<i64>, right: Option<i64>) -> bool {
        matches!((left, right), (Some(a), Some(b)) if a < b)
    }

    /// JavaScript's `x > previousX` when `previousX` may be `undefined`.
    fn option_greater(left: i64, right: Option<i64>) -> bool {
        matches!(right, Some(value) if left > value)
    }

    /// Myers' O(ND) shortest-edit-script search, returning the operations in
    /// **reverse** document order.
    ///
    /// `None` only when the trace could not be indexed by an `i32`, which is
    /// the `ERR_OUT_OF_RANGE` Node raises for `myersDiff input size`.
    pub(crate) fn myers_diff(
        actual: &[String],
        expected: &[String],
        check_comma_disparity: bool,
    ) -> Option<Vec<(i64, String)>> {
        let actual_length = actual.len();
        let expected_length = expected.len();
        // Node sizes `v` at `2 * max + 1` and indexes it with
        // `diagonalIndex + max`, so `center` is the array's middle and the
        // allocation is `i32`-bounded by construction.
        let max = actual_length + expected_length;
        if max > i32::MAX as usize {
            return None;
        }
        let center = max as i64;
        let mut v = vec![0i64; 2 * max + 1];
        let mut trace: Vec<Vec<i64>> = Vec::new();

        for diff_level in 0..=max {
            trace.push(v.clone());

            let level = diff_level as i64;
            let mut diagonal_index = -level;
            while diagonal_index <= level {
                let offset = (diagonal_index + center) as usize;
                let previous = previous_offset(&v, offset);
                let next = next_offset(&v, offset);
                let take_next = diagonal_index == -level
                    || (diagonal_index != level && option_less(previous, next));
                // `undefined` and `NaN` both have to survive as an absence
                // rather than collapse to zero, because zero is a diagonal a
                // real search can be on. Only the `max == 0` case and the
                // first diagonal of the first level can produce one, and both
                // are unreachable from `error_diff` — but "unreachable" is not
                // "impossible", and the store below is what Node does with it.
                let x_option = if take_next {
                    next
                } else {
                    previous.map(|value| value + 1)
                };
                let mut x = match x_option {
                    Some(value) => value,
                    None => {
                        v[offset] = 0;
                        diagonal_index += 2;
                        continue;
                    }
                };
                let mut y = x - diagonal_index;

                while (x as usize) < actual_length
                    && (y as usize) < expected_length
                    && are_lines_equal(
                        &actual[x as usize],
                        &expected[y as usize],
                        check_comma_disparity,
                    )
                {
                    x += 1;
                    y += 1;
                }

                v[offset] = x;

                if x as usize >= actual_length && y as usize >= expected_length {
                    return Some(backtrack(
                        &trace,
                        actual,
                        expected,
                        check_comma_disparity,
                        center,
                    ));
                }

                diagonal_index += 2;
            }
        }
        None
    }

    fn backtrack(
        trace: &[Vec<i64>],
        actual: &[String],
        expected: &[String],
        check_comma_disparity: bool,
        center: i64,
    ) -> Vec<(i64, String)> {
        let mut x = actual.len() as i64;
        let mut y = expected.len() as i64;
        let mut result: Vec<(i64, String)> = Vec::new();

        for diff_level in (0..trace.len()).rev() {
            let v = &trace[diff_level];
            let level = diff_level as i64;
            let diagonal_index = x - y;
            let offset = (diagonal_index + center) as usize;

            let previous_diagonal_index = if diagonal_index == -level
                || (diagonal_index != level
                    && option_less(previous_offset(v, offset), next_offset(v, offset)))
            {
                diagonal_index + 1
            } else {
                diagonal_index - 1
            };

            let previous_x = v.get((previous_diagonal_index + center) as usize).copied();
            let previous_y = previous_x.map(|value| value - previous_diagonal_index);

            while option_greater(x, previous_x) && option_greater(y, previous_y) {
                let actual_item = &actual[(x - 1) as usize];
                let value = if check_comma_disparity && !actual_item.ends_with(',') {
                    expected[(y - 1) as usize].clone()
                } else {
                    actual_item.clone()
                };
                result.push((NOP, value));
                x -= 1;
                y -= 1;
            }

            if diff_level > 0 {
                if option_greater(x, previous_x) {
                    x -= 1;
                    result.push((INSERT, actual[x as usize].clone()));
                } else {
                    y -= 1;
                    result.push((DELETE, expected[y as usize].clone()));
                }
            }
        }

        result
    }

    /// A rendered diff, and whether the renderer elided lines.
    pub(crate) struct PrintedDiff {
        pub(crate) message: String,
        pub(crate) skipped: bool,
    }

    /// Node's `printMyersDiff`.
    pub(crate) fn print_myers_diff(
        diff: &[(i64, String)],
        operator: &str,
        colors: &Colors,
    ) -> PrintedDiff {
        let mut message = String::new();
        let mut skipped = false;
        let mut nop_count = 0usize;

        for diff_idx in (0..diff.len()).rev() {
            let (operation, value) = &diff[diff_idx];
            let previous_operation = if diff_idx < diff.len() - 1 {
                Some(diff[diff_idx + 1].0)
            } else {
                None
            };

            if previous_operation == Some(NOP) && *operation != NOP {
                if nop_count == NOP_LINES_TO_COLLAPSE + 1 {
                    message.push_str(&format!("{}  {}\n", colors.white, diff[diff_idx + 1].1));
                } else if nop_count == NOP_LINES_TO_COLLAPSE + 2 {
                    message.push_str(&format!("{}  {}\n", colors.white, diff[diff_idx + 2].1));
                    message.push_str(&format!("{}  {}\n", colors.white, diff[diff_idx + 1].1));
                } else if nop_count >= NOP_LINES_TO_COLLAPSE + 3 {
                    message.push_str(&format!("{}...{}\n", colors.blue, colors.white));
                    message.push_str(&format!("{}  {}\n", colors.white, diff[diff_idx + 1].1));
                    skipped = true;
                }
                nop_count = 0;
            }

            match *operation {
                INSERT => {
                    if operator == "partialDeepStrictEqual" {
                        // A partial diff's "extra" lines are the ones the
                        // assertion *tolerates*, so the marker is a space
                        // rather than a `+` once colour is on — and the
                        // column still has to line up with the `-` lines, so
                        // it is `marker + " " + value`, not `"  " + value`.
                        message.push_str(&format!(
                            "{}{} {}{}\n",
                            colors.gray,
                            if colors.has_colors { " " } else { "+" },
                            value,
                            colors.white
                        ));
                    } else {
                        message.push_str(&format!("{}+{} {}\n", colors.green, colors.white, value));
                    }
                }
                DELETE => {
                    message.push_str(&format!("{}-{} {}\n", colors.red, colors.white, value));
                }
                _ => {
                    if nop_count < NOP_LINES_TO_COLLAPSE {
                        message.push_str(&format!("{}  {}\n", colors.white, value));
                    }
                    nop_count += 1;
                }
            }
        }

        PrintedDiff {
            message: format!("\n{}", message.trim_end()),
            skipped,
        }
    }

    /// Node's `printSimpleMyersDiff` — the character-level diff used when a
    /// short pair of strings is compared and the output can be painted.
    pub(crate) fn print_simple_myers_diff(diff: &[(i64, String)], colors: &Colors) -> String {
        let mut message = String::new();
        for diff_idx in (0..diff.len()).rev() {
            let (operation, value) = &diff[diff_idx];
            let color = match *operation {
                INSERT => colors.green,
                DELETE => colors.red,
                _ => colors.white,
            };
            message.push_str(color);
            message.push_str(value);
            message.push_str(colors.white);
        }
        format!("\n{message}")
    }

    /// `kMaxShortStringLength` — below this combined length the diff is the
    /// inline `a !== b` form rather than a block.
    const MAX_SHORT_STRING_LENGTH: usize = 12;

    /// Node's `kReadableOperator`: the sentence each operator leads with.
    fn readable_operator(operator: &str) -> &'static str {
        match operator {
            "deepStrictEqual" => "Expected values to be strictly deep-equal:",
            "partialDeepStrictEqual" => "Expected values to be partially and strictly deep-equal:",
            "strictEqual" => "Expected values to be strictly equal:",
            "strictEqualObject" => "Expected \"actual\" to be reference-equal to \"expected\":",
            "deepEqual" => "Expected values to be loosely deep-equal:",
            "notDeepStrictEqual" => "Expected \"actual\" not to be strictly deep-equal to:",
            "notStrictEqual" => "Expected \"actual\" to be strictly unequal to:",
            "notStrictEqualObject" => {
                "Expected \"actual\" not to be reference-equal to \"expected\":"
            }
            "notDeepEqual" => "Expected \"actual\" not to be loosely deep-equal to:",
            "notIdentical" => "Values have same structure but are not reference-equal:",
            "notDeepEqualUnequal" => "Expected values not to be loosely deep-equal:",
            _ => "",
        }
    }

    /// What the fragment cannot tell Rust, passed as one tag per side.
    ///
    /// Four of Node's rules need a fact about the *value* rather than about
    /// its inspected text, and all four are decided by `typeof` plus one
    /// equality test — so one mutually exclusive tag answers all of them:
    ///
    /// * `checkCommaDisparity` is `actual != null && typeof actual === "object"`;
    /// * `checkOperator` reports `strictEqual` between two objects *or two
    ///   functions* as a reference comparison, and `typeof` separates those;
    /// * `getStackedDiff`'s caret indicator and `getSimpleDiff`'s quote
    ///   accounting both ask `typeof value === "string"`;
    /// * `getSimpleDiff`'s inline form is suppressed when *both* sides are
    ///   literally `0` — the one test in the family that is not a `typeof`,
    ///   which is why [`ValueKind::Zero`] exists rather than a flag.
    ///
    /// `Zero` means the primitive, so `-0` and `Object(0)` and `"0"` are all
    /// *not* `Zero`, which is exactly what `originalActual !== 0` says.
    ///
    /// Encoding this as tags rather than as JSON values keeps the op total:
    /// there is no path on which Rust has to guess, and the fragment does
    /// not have to restate a formatting rule to work around a missing
    /// argument.
    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    pub(crate) enum ValueKind {
        /// `typeof value === "object" && value !== null`.
        Object,
        /// `typeof value === "string"`.
        Str,
        /// `typeof value === "function"`.
        Func,
        /// `value === 0`, the primitive (`-0` included).
        Zero,
        /// Everything else, including `null` and `undefined`.
        Other,
    }

    impl ValueKind {
        pub(crate) fn parse(raw: &str) -> Option<Self> {
            match raw {
                "object" => Some(Self::Object),
                "string" => Some(Self::Str),
                "function" => Some(Self::Func),
                "zero" => Some(Self::Zero),
                "other" => Some(Self::Other),
                _ => None,
            }
        }
    }

    /// Node's `checkOperator`: `strictEqual` between two objects is reported
    /// as a *reference* comparison, which has a different sentence.
    fn check_operator(operator: &str, actual: ValueKind, expected: ValueKind) -> String {
        if operator == "strictEqual"
            && ((actual == ValueKind::Object && expected == ValueKind::Object)
                || (actual == ValueKind::Func && expected == ValueKind::Func))
        {
            return "strictEqualObject".to_string();
        }
        operator.to_string()
    }

    /// Node's `isSimpleDiff`: both renderings are one line, and at least one
    /// side is not an object.
    fn is_simple_diff(
        actual: ValueKind,
        inspected_actual_lines: &[&str],
        expected: ValueKind,
        inspected_expected_lines: &[&str],
    ) -> bool {
        if inspected_actual_lines.len() > 1 || inspected_expected_lines.len() > 1 {
            return false;
        }
        actual != ValueKind::Object || expected != ValueKind::Object
    }

    /// Node's `getStackedDiff`: the two-line `+`/`-` block, plus the caret
    /// indicator.
    ///
    /// Both arguments are the *first inspected line* of each side, so Node's
    /// `typeof actual === 'string'` test is always true here — it is asking
    /// about the two strings being rendered, not about the two values that
    /// produced them. Reading it as a value test (which is what passing the
    /// `ValueKind`s in would do) silently drops the caret from every
    /// object-vs-object diff: `[Function: a]` vs `[Function: b]` still has a
    /// column worth pointing at.
    fn stacked_diff(actual: &str, expected: &str, colors: &Colors) -> String {
        let mut message = format!(
            "\n{}+{} {}\n{}- {}{}",
            colors.green, colors.white, actual, colors.red, colors.white, expected
        );
        let is_string_comparison = true;
        // Node reads the width from `process.stderr.columns` when stderr is a
        // TTY and falls back to 80. There is no TTY here, so 80 is not a
        // default but the only value the comparison can have.
        let strings_len = actual.chars().count() + expected.chars().count();
        if is_string_comparison && strings_len <= 80 {
            let expected_chars: Vec<char> = expected.chars().collect();
            let mut indicator_idx: i64 = -1;
            for (i, ch) in actual.chars().enumerate() {
                if expected_chars.get(i) != Some(&ch) {
                    // Node skips the first three characters because the
                    // quotes make the difference apparent that much sooner.
                    if i >= 3 {
                        indicator_idx = i as i64;
                    }
                    break;
                }
            }
            if indicator_idx != -1 {
                message.push_str(&format!("\n{}^", " ".repeat(indicator_idx as usize + 2)));
            }
        }
        message
    }

    /// Node's `getSimpleDiff`.
    /// The header is `None` when Node's `getSimpleDiff` has no `header`
    /// field at all, which is a different thing from `header: ''`. Node's
    /// caller is `if (typeof simpleDiff.header !== 'undefined')`, so an
    /// *absent* header leaves `+ actual - expected` in place while an empty
    /// one clears it — and the inline form is the only arm that returns the
    /// empty string.
    fn simple_diff(
        actual: &str,
        original_actual_kind: ValueKind,
        expected: &str,
        original_expected_kind: ValueKind,
        colors: &Colors,
    ) -> (String, Option<String>) {
        let mut strings_len = actual.chars().count() + expected.chars().count();
        if original_actual_kind == ValueKind::Str {
            strings_len = strings_len.saturating_sub(2);
        }
        if original_expected_kind == ValueKind::Str {
            strings_len = strings_len.saturating_sub(2);
        }
        // Node's guard is `originalActual !== 0 || originalExpected !== 0`,
        // where the operands are the *values*, not their renderings: two
        // zeros print as `0 !== 0`, which is the one case where the inline
        // form is suppressed in favour of the block diff.
        if strings_len <= MAX_SHORT_STRING_LENGTH
            && (original_actual_kind != ValueKind::Zero
                || original_expected_kind != ValueKind::Zero)
        {
            return (format!("{actual} !== {expected}"), Some(String::new()));
        }

        let is_string_comparison =
            original_actual_kind == ValueKind::Str && original_expected_kind == ValueKind::Str;
        if is_string_comparison && !colors.green.is_empty() {
            let actual_chars: Vec<String> = actual.chars().map(|c| c.to_string()).collect();
            let expected_chars: Vec<String> = expected.chars().map(|c| c.to_string()).collect();
            let diff = myers_diff(&actual_chars, &expected_chars, false).unwrap_or_default();
            let header = format!(
                "{}actual{} {}expected{}",
                colors.green, colors.white, colors.red, colors.white
            );
            return (print_simple_myers_diff(&diff, colors), Some(header));
        }

        (stacked_diff(actual, expected, colors), None)
    }

    /// Node's `createErrDiff`: the whole `AssertionError.message` body for a
    /// comparison that failed.
    ///
    /// `actual` and `expected` are the two `inspect` renderings, not the
    /// values. That is the entire reason this function can be Rust: from
    /// here down, the only thing that matters is text.
    /// One side of the comparison: the rendered text plus the tag that
    /// describes the *value* behind it.
    ///
    /// The two always travel together. Node's rules ask "is this an object",
    /// "is this a string", "is this literally `0`" — questions about the
    /// value, which the rendering alone cannot answer — so splitting them
    /// into two positional parameters is how they get swapped.
    pub(crate) struct Side<'a> {
        /// `util.inspect` output for this side.
        pub(crate) text: &'a str,
        /// What `util.inspect` saw, as reported by the assert fragment.
        pub(crate) kind: ValueKind,
    }

    impl<'a> Side<'a> {
        /// The rendering split into lines, which is the form both the
        /// simple-diff and Myers paths want.
        fn lines(&self) -> Vec<&'a str> {
            self.text.split('\n').collect()
        }
    }

    pub(crate) fn error_diff(
        operator: &str,
        actual: Side<'_>,
        expected: Side<'_>,
        custom_message: Option<&str>,
        diff_type: &str,
        has_colors: bool,
    ) -> String {
        let actual_kind = actual.kind;
        let expected_kind = expected.kind;
        let colors = colors(has_colors);
        let mut operator = check_operator(operator, actual_kind, expected_kind);

        let mut skipped = false;
        let message;
        let inspected_actual_lines = actual.lines();
        let inspected_expected_lines = expected.lines();
        let actual = actual.text;
        let expected = expected.text;
        let show_simple_diff = is_simple_diff(
            actual_kind,
            &inspected_actual_lines,
            expected_kind,
            &inspected_expected_lines,
        );
        let mut header = format!(
            "{}+ actual{} {}- expected{}",
            colors.green, colors.white, colors.red, colors.white
        );

        if show_simple_diff {
            let first_actual = inspected_actual_lines.first().copied().unwrap_or("");
            let first_expected = inspected_expected_lines.first().copied().unwrap_or("");
            let (simple_message, simple_header) = simple_diff(
                first_actual,
                actual_kind,
                first_expected,
                expected_kind,
                &colors,
            );
            message = simple_message;
            if let Some(simple_header) = simple_header {
                header = simple_header;
            }
        } else if actual == expected {
            // Structurally identical but a different reference. Node swaps
            // the sentence rather than printing a diff of a value against
            // itself, which would be an empty one.
            operator = "notIdentical".to_string();
            if inspected_actual_lines.len() > 50 && diff_type != "full" {
                message = format!("{}\n...}}", inspected_actual_lines[..50].join("\n"));
                skipped = true;
            } else {
                message = inspected_actual_lines.join("\n");
            }
            header = String::new();
        } else {
            let check_comma_disparity = actual_kind == ValueKind::Object;
            let actual_owned: Vec<String> = inspected_actual_lines
                .iter()
                .map(|s| s.to_string())
                .collect();
            let expected_owned: Vec<String> = inspected_expected_lines
                .iter()
                .map(|s| s.to_string())
                .collect();
            let diff = myers_diff(&actual_owned, &expected_owned, check_comma_disparity)
                .unwrap_or_default();
            let printed = print_myers_diff(&diff, &operator, &colors);
            message = printed.message;
            if operator == "partialDeepStrictEqual" {
                header = format!(
                    "{}{}actual{} {}- expected{}",
                    colors.gray,
                    if colors.has_colors { "" } else { "+ " },
                    colors.white,
                    colors.red,
                    colors.white
                );
            }
            if printed.skipped {
                skipped = true;
            }
        }

        let error_message = match custom_message {
            Some(text) if !text.is_empty() => text.to_string(),
            _ => readable_operator(&operator).to_string(),
        };
        let header_message = format!("{error_message}\n{header}");
        let skipped_message = if skipped { "\n... Skipped lines" } else { "" };

        format!("{header_message}{skipped_message}\n{message}\n")
    }
}

#[cfg(test)]
mod tests {
    use super::diff::{colors, error_diff, myers_diff, print_myers_diff, Side, ValueKind};
    use super::EXPORTS;

    fn lines(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| value.to_string()).collect()
    }

    /// A long run of unchanged lines must elide, and the threshold is
    /// *eight*, not five.
    ///
    /// It is worth being exact about, because the five in
    /// `kNopLinesToCollapse` is not the threshold: the first five NOPs of a
    /// run print unconditionally, and then the boundary arms print one more
    /// at six and two more at seven — so a run of seven still shows every
    /// line and the `...` only appears once the run reaches eight. Measured
    /// against Node v24.16.0 rather than derived, which is why the fixture
    /// case for this uses an inspected array: its `[` … `]` lines are NOPs
    /// too, and counting only the elements gives the wrong boundary by two.
    #[test]
    fn a_long_run_of_unchanged_lines_collapses() {
        let actual = lines(&["a", "b", "c", "d", "e", "f", "g", "h", "Z"]);
        let expected = lines(&["a", "b", "c", "d", "e", "f", "g", "h", "y"]);
        let diff = myers_diff(&actual, &expected, false).expect("diff");
        let printed = print_myers_diff(&diff, "deepStrictEqual", &colors(false));
        assert!(
            printed.skipped,
            "an eight-line run must elide: {}",
            printed.message
        );
        assert!(printed.message.contains("..."), "{}", printed.message);
    }

    /// Seven unchanged lines are the last run that still prints in full —
    /// the boundary the `nop_count == 6` and `== 7` arms exist for.
    #[test]
    fn a_seven_line_run_still_prints_in_full() {
        let actual = lines(&["a", "b", "c", "d", "e", "f", "g", "Z"]);
        let expected = lines(&["a", "b", "c", "d", "e", "f", "g", "y"]);
        let diff = myers_diff(&actual, &expected, false).expect("diff");
        let printed = print_myers_diff(&diff, "deepStrictEqual", &colors(false));
        assert!(
            !printed.skipped,
            "seven lines must not elide: {}",
            printed.message
        );
        assert!(!printed.message.contains("..."), "{}", printed.message);
    }

    /// A short run prints every line. This is the boundary the `nop_count ==
    /// 6` and `== 7` arms exist for: at exactly six and seven the renderer
    /// prints the first line after the run *plus* one more, so a run that
    /// only just crossed the threshold still shows its context.
    #[test]
    fn a_short_run_of_unchanged_lines_prints_in_full() {
        let actual = lines(&["a", "b", "c", "Z"]);
        let expected = lines(&["a", "b", "c", "y"]);
        let diff = myers_diff(&actual, &expected, false).expect("diff");
        let printed = print_myers_diff(&diff, "deepStrictEqual", &colors(false));
        assert!(!printed.skipped, "{}", printed.message);
        assert!(!printed.message.contains("..."), "{}", printed.message);
        for line in ["a", "b", "c"] {
            assert!(
                printed.message.contains(line),
                "{line} missing from {}",
                printed.message
            );
        }
    }

    /// The comma-disparity rule: two renderings that differ only by a
    /// trailing comma are *not* a diff, and rendering one would put a
    /// `-`/`+` pair on screen for a difference that is not there.
    #[test]
    fn a_trailing_comma_is_not_a_difference() {
        let actual = lines(&["  a: 1"]);
        let expected = lines(&["  a: 1,"]);
        assert!(myers_diff(&actual, &expected, true)
            .expect("diff")
            .iter()
            .all(|(operation, _)| *operation == 0));
        // With the rule off the same pair *is* a difference, which is what
        // makes the flag load-bearing rather than decorative.
        assert!(myers_diff(&actual, &expected, false)
            .expect("diff")
            .iter()
            .any(|(operation, _)| *operation != 0));
    }

    /// The minimal script node picks, on the smallest pair where two minimal
    /// scripts exist.
    ///
    /// `['c', 'a']` against `['b', 'c', 'b', 'c']` has exactly one insert
    /// and three deletes either way; the only question is *which* `'c'` is
    /// the unchanged one. Node keeps the second. This is the case that
    /// decides the diff engine cannot be swapped for `similar` — see the
    /// module documentation — so it is pinned here.
    ///
    /// The expected text is the block `print_myers_diff` owns. The `  [` /
    /// `  ]` framing and the `'...'` quoting around it come from
    /// `util.inspect` upstream of the diff, which is why the pair is fed in
    /// as bare lines rather than as an inspected array; the run against
    /// Node v24.16.0 that produced `- 'b', / 'c' / + 'a' / - 'b', / - 'c'`
    /// is the same run in the same order.
    #[test]
    fn the_minimal_script_is_nodes_choice_and_not_just_any_minimal_script() {
        let actual = lines(&["c", "a"]);
        let expected = lines(&["b", "c", "b", "c"]);
        let diff = myers_diff(&actual, &expected, false).expect("diff");
        assert_eq!(
            print_myers_diff(&diff, "deepStrictEqual", &colors(false)).message,
            "\n- b\n  c\n+ a\n- b\n- c"
        );
    }

    /// The operations come back in reverse document order, so the renderer
    /// walks them backwards. A forward read would render the diff inside out.
    #[test]
    fn the_operations_come_back_in_reverse_document_order() {
        let actual = lines(&["one", "two"]);
        let expected = lines(&["one", "TWO"]);
        let diff = myers_diff(&actual, &expected, false).expect("diff");
        let rendered = print_myers_diff(&diff, "deepStrictEqual", &colors(false)).message;
        let one_at = rendered.find("one").expect("first line rendered");
        let two_at = rendered.find("two").expect("second line rendered");
        assert!(one_at < two_at, "document order is {rendered}");
    }

    /// Two short primitives get the inline form, not a block. `1 !== '1'` is
    /// the sentence a reader wants; a `+`/`-` pair around two one-character
    /// renderings is noise.
    #[test]
    fn two_short_primitives_render_inline() {
        let message = error_diff(
            "deepStrictEqual",
            Side {
                text: "1",
                kind: ValueKind::Other,
            },
            Side {
                text: "'1'",
                kind: ValueKind::Other,
            },
            None,
            "simple",
            false,
        );
        assert!(message.contains("1 !== '1'"), "{message}");
        assert!(
            message.starts_with("Expected values to be strictly deep-equal:"),
            "{message}"
        );
    }

    /// The quote accounting is why two four-character strings still render
    /// inline: eight characters is over the threshold, but the two pairs of
    /// quotes are subtracted first.
    #[test]
    fn the_quote_accounting_decides_the_inline_form() {
        let message = error_diff(
            "strictEqual",
            Side {
                text: "'abcd'",
                kind: ValueKind::Str,
            },
            Side {
                text: "'abce'",
                kind: ValueKind::Str,
            },
            None,
            "simple",
            false,
        );
        assert!(message.contains("'abcd' !== 'abce'"), "{message}");
    }

    /// Two objects render as a unified diff, and the header names which side
    /// is which — a diff without that is a diff nobody can act on.
    #[test]
    fn two_objects_render_a_unified_diff() {
        let message = error_diff(
            "deepStrictEqual",
            Side {
                text: "{\n  a: 1\n}",
                kind: ValueKind::Object,
            },
            Side {
                text: "{\n  a: 2\n}",
                kind: ValueKind::Object,
            },
            None,
            "simple",
            false,
        );
        assert!(message.contains("+ actual"), "{message}");
        assert!(message.contains("- expected"), "{message}");
        assert!(message.contains("+   a: 1"), "{message}");
        assert!(message.contains("-   a: 2"), "{message}");
    }

    /// Two functions take the same reference-comparison sentence as two
    /// objects, and they need their own tag to get there: `typeof` reports
    /// `"function"`, so the object tag does not match them. Getting this
    /// wrong prints "strictly equal" for two distinct functions, which is a
    /// promise the operator never makes.
    #[test]
    fn strict_equal_between_functions_reports_a_reference_comparison() {
        let message = error_diff(
            "strictEqual",
            Side {
                text: "[Function: a]",
                kind: ValueKind::Func,
            },
            Side {
                text: "[Function: a]",
                kind: ValueKind::Func,
            },
            None,
            "simple",
            false,
        );
        assert!(message.contains("reference-equal"), "{message}");
    }

    /// Two strings are *not* a reference comparison. The rule reads
    /// `typeof actual === "object"` or `typeof actual === "function"`; a
    /// pair of strings satisfies neither, so it keeps the value sentence
    /// even though `strictEqual` on two equal strings is a mismatch.
    #[test]
    fn strict_equal_between_strings_is_a_value_comparison() {
        let message = error_diff(
            "strictEqual",
            Side {
                text: "'ab'",
                kind: ValueKind::Str,
            },
            Side {
                text: "'ab'",
                kind: ValueKind::Str,
            },
            None,
            "simple",
            false,
        );
        assert!(
            message.contains("Expected values to be strictly equal:"),
            "{message}"
        );
        assert!(!message.contains("reference-equal"), "{message}");
    }

    /// `0 !== 0` is the one inline form Node suppresses, because printing it
    /// would state the contradiction the assertion exists to report. The
    /// guard is on the *values*, so a boxed zero or a `"0"` string still
    /// renders inline.
    #[test]
    fn two_zeros_fall_out_of_the_inline_form() {
        let block = error_diff(
            "deepStrictEqual",
            Side {
                text: "0",
                kind: ValueKind::Zero,
            },
            Side {
                text: "0",
                kind: ValueKind::Zero,
            },
            None,
            "simple",
            false,
        );
        assert!(!block.contains("0 !== 0"), "{block}");
        let inline = error_diff(
            "deepStrictEqual",
            Side {
                text: "0",
                kind: ValueKind::Object,
            },
            Side {
                text: "0",
                kind: ValueKind::Other,
            },
            None,
            "simple",
            false,
        );
        assert!(inline.contains("0 !== 0"), "{inline}");
    }

    /// A caller-supplied message replaces the sentence rather than being
    /// appended to it. Node's `getErrorMessage` is `message ||
    /// kReadableOperator[operator]`, and the diff still follows.
    #[test]
    fn a_custom_message_replaces_the_sentence() {
        let message = error_diff(
            "deepStrictEqual",
            Side {
                text: "{\n  a: 1\n}",
                kind: ValueKind::Object,
            },
            Side {
                text: "{\n  a: 2\n}",
                kind: ValueKind::Object,
            },
            Some("values must line up"),
            "simple",
            false,
        );
        assert!(message.starts_with("values must line up\n"), "{message}");
        assert!(!message.contains("Expected values to be"), "{message}");
    }

    /// `strictEqual` between two objects is a *reference* comparison, and
    /// says so. Reporting it as a value comparison would promise a diff the
    /// operator never produces.
    #[test]
    fn strict_equal_between_objects_reports_a_reference_comparison() {
        let message = error_diff(
            "strictEqual",
            Side {
                text: "{\n  a: 1\n}",
                kind: ValueKind::Object,
            },
            Side {
                text: "{\n  a: 1\n}",
                kind: ValueKind::Object,
            },
            None,
            "simple",
            false,
        );
        assert!(message.contains("reference-equal"), "{message}");
    }

    /// `partialDeepStrictEqual` has its own sentence *and* its own diff
    /// marker: the lines the partial comparison tolerated are shown with a
    /// leading space rather than a `+`, because they are not additions.
    #[test]
    fn partial_deep_strict_equal_has_its_own_sentence_and_marker() {
        let message = error_diff(
            "partialDeepStrictEqual",
            Side {
                text: "{\n  a: 1\n}",
                kind: ValueKind::Object,
            },
            Side {
                text: "{\n  a: 2\n}",
                kind: ValueKind::Object,
            },
            None,
            "simple",
            false,
        );
        assert!(
            message.contains("partially and strictly deep-equal"),
            "{message}"
        );
        assert!(message.contains("+ actual"), "{message}");
    }

    /// The same structure on both sides is `notIdentical`, not an empty
    /// diff. This is the case a caller hits when two `Set`s or `Map`s with
    /// equal contents fail a reference comparison.
    #[test]
    fn equal_renderings_of_different_references_say_not_identical() {
        let message = error_diff(
            "strictEqual",
            Side {
                text: "{\n  a: 1\n}",
                kind: ValueKind::Object,
            },
            Side {
                text: "{\n  a: 1\n}",
                kind: ValueKind::Object,
            },
            None,
            "simple",
            false,
        );
        assert!(
            message.contains("same structure but are not reference-equal"),
            "{message}"
        );
    }

    /// Node's export list, verified against the recording rather than
    /// against a count. A count would pass with one name swapped for
    /// another, and a swapped name is a link-time `SyntaxError` for whoever
    /// imported it.
    #[test]
    fn the_export_list_is_nodes() {
        let baseline: serde_json::Value =
            serde_json::from_str(include_str!("../../../tests/fixtures/assert_node.json"))
                .expect("baseline parses");
        let recorded = baseline["shape"]["keys"]
            .as_array()
            .expect("shape.keys is an array");
        let mut want: Vec<&str> = recorded.iter().filter_map(|value| value.as_str()).collect();
        want.sort_unstable();
        let mut got: Vec<&str> = EXPORTS.to_vec();
        got.sort_unstable();
        assert_eq!(got, want);
    }
}
