//! `node:zlib` — the synchronous compression surface the extension corpus
//! calls.
//!
//! # Why this file exists when the ops already did
//!
//! Every behaviour here was already Rust: `zlib.deflate` / `inflate` /
//! `gzip` / `gunzip` / `deflateRaw` / `inflateRaw` are [`crate::deflate`]'s
//! pure-Rust RFC 1951/1950/1952 codec, and `zlib.zstdCompress` /
//! `zstdDecompress` / `crc32` sit on the workspace's `zstd = 0.13`. What
//! the prelude still owned was the *module object* and every scrap of
//! validation in front of those ops — and that is where the bugs were.
//! This is the [`super::os`] move applied to the family that needed it
//! most: the op table does not move, the contract does.
//!
//! # What the differential found
//!
//! `tests/fixtures/zlib_probe.mjs` runs verbatim here and under Node
//! v24.16.0, which recorded `tests/fixtures/zlib_node.json`. Four
//! divergences, all of the same shape — the prelude coerced and Node did
//! not:
//!
//! 1. **`options.level` was checked with `Number(...)` and
//!    `Number.isInteger(...)`.** That accepts the two things Node rejects
//!    (`level: "3"`) and rejects the one Node accepts (`level: 1.5`). The
//!    real rule, measured: the value must be of *type* number; it must be
//!    finite; the **raw** value must lie in `-1..=9` (`level: -1.5` is out
//!    of range even though truncating it would give the in-range `-1`);
//!    `NaN` is accepted and means zlib's default; and anything else
//!    truncates **toward zero** (`-0.5` compresses as level 0, not -1).
//! 2. **`options.level` was honoured for the zstd family. Node ignores
//!    it.** Only `options.params` reaches `zstdCompressSync`, and
//!    `params[ZSTD_c_compressionLevel]` is the whole of what the corpus
//!    uses — `packages/ai/src/api/openai-codex-responses.ts` asks for
//!    level 3 that way.
//! 3. **`options.params` was read behind a `!== undefined` guard.** An
//!    explicit `params: { 100: undefined }` is a `TypeError` on Node —
//!    every value in the bag must be a number — and the guard made it
//!    silently mean "default".
//! 4. **The byte argument went through `Buffer.from`, which accepts a
//!    plain `Array`.** Node's gate is narrower: a string (read as UTF-8),
//!    a `Buffer`, any `TypedArray`, a `DataView` or an `ArrayBuffer`, and
//!    nothing else. `zlib.deflateSync([1, 2, 3])` throws on Node and
//!    returned a buffer here.
//!
//! # The constants are the library's, not a transcription
//!
//! `zlib.constants` is 44 zlib names, 63 Brotli names and 63 zstd names on
//! Node. The zstd half is **not** typed in by hand: every value is read
//! off the `zstd-sys` enums that `zstd::zstd_safe::zstd_sys` re-exports
//! (`ZSTD_cParameter`, `ZSTD_dParameter`, `ZSTD_strategy`,
//! `ZSTD_EndDirective`, `ZSTD_ErrorCode`), so a zstd upgrade moves the
//! table and a renamed variant is a compile error rather than a silently
//! stale number. `the_zstd_constants_are_the_librarys` asserts the table
//! against Node's recorded values.
//!
//! The same re-export retires a hand-rolled lookup: `zstd_error_code` used
//! to match the `ZSTD_getErrorName()` *prose* against seven written-out
//! strings and answer `ZSTD_error_GENERIC` for everything else. It now
//! builds its table from the library's own `ZSTD_ErrorCode` enum, so all
//! 28 codes resolve.
//!
//! The zlib `Z_*` half is a Rust table like [`super::constants`]'s:
//! `flate2` is the DEFLATE *implementation* [`crate::deflate`] runs on, but
//! the `Z_*` set is part of zlib's C API and is not re-exported as a Rust
//! enum by any crate in the graph. `ZLIB_VERNUM` reports the zlib Node ships
//! (1.3.1) rather than a version of our own, because the only thing a
//! caller does with it is compare it against a Node-derived constant.
//! Brotli is absent: there is no Brotli codec here to bridge, and
//! publishing the constants for a codec the module cannot run would be a
//! lie a caller could act on.

use std::sync::LazyLock;

use serde_json::{json, Value};
use zstd::zstd_safe::zstd_sys as zsys;

use super::VirtualModule;

/// The module this file implements.
pub(crate) const MODULE: VirtualModule = VirtualModule {
    specifier: "node:zlib",
    aliases: &["zlib"],
    exports: EXPORTS,
    install_script: INSTALL_SCRIPT,
};

/// Every name the module publishes, in published order.
///
/// Node publishes forty-five. This host ships the nine synchronous entry
/// points, `unzipSync`, `constants`, `codes`, and the fourteen
/// gzip/deflate streaming names: twenty-six. The remaining nineteen are the
/// eleven bare names
/// (`gzip`, `gunzip`, …, which are Node's *callback* one-shots rather than
/// stream factories), the four `Brotli` / `Zstd` class pairs with their
/// factories, `brotliCompressSync` / `brotliDecompressSync`, `unzipSync`
/// and the deprecated `codes` table. Each missing name is a row in
/// `docs/NODE_BUILTINS.md` rather than an accident.
///
/// `Zlib` is absent from both lists on purpose: Node keeps its base class
/// internal, so it is not a name here either.
pub(crate) const EXPORTS: &[&str] = &[
    "zstdCompressSync",
    "zstdDecompressSync",
    // The Brotli family: the codec the workspace already depended on, with
    // no name published over it until now.
    "brotliCompressSync",
    "brotliDecompressSync",
    "deflateSync",
    "inflateSync",
    "deflateRawSync",
    "inflateRawSync",
    "gzipSync",
    "gunzipSync",
    "crc32",
    "constants",
    "codes",
    "unzipSync",
    "Deflate",
    "DeflateRaw",
    "Gunzip",
    "Gzip",
    "Inflate",
    "InflateRaw",
    "Unzip",
    "createDeflate",
    "createDeflateRaw",
    "createGunzip",
    "createGzip",
    "createInflate",
    "createInflateRaw",
    "createUnzip",
    // The Brotli and zstd stream families. Their classes and factories are
    // published by the streaming fragment (`runtime/zlib-stream-module.js`),
    // which augments this module object — the same split the gzip/deflate
    // names above already use.
    "BrotliCompress",
    "BrotliDecompress",
    "ZstdCompress",
    "ZstdDecompress",
    "createBrotliCompress",
    "createBrotliDecompress",
    "createZstdCompress",
    "createZstdDecompress",
    // Node publishes each codec under a bare factory name as well as the
    // `create*` one (`zlib.gzip()` returns a stream; `zlib.Gzip` is the
    // class). The bare spellings are what the corpus calls.
    "brotliCompress",
    "brotliDecompress",
    "zstdCompress",
    "zstdDecompress",
    "deflate",
    "deflateRaw",
    "gzip",
    "gunzip",
    "inflate",
    "inflateRaw",
    "unzip",
];

/// `ZSTD_c_compressionLevel`, read off the library.
///
/// The prelude hardcoded `100`. The re-export means the key an extension
/// writes in `options.params` and the key the host reads are the same
/// enum variant, so they cannot drift.
pub(crate) const ZSTD_COMPRESSION_LEVEL_PARAM: i64 =
    zsys::ZSTD_cParameter::ZSTD_c_compressionLevel as i64;

/// The zlib half of `zlib.constants`, as Node reports it.
///
/// `None` is a real Node value, not an omission: `Z_MAX_CHUNK` is
/// undefined there, and publishing a number would be a different number,
/// not a better one.
const ZLIB_TABLE: &[(&str, Option<i64>)] = &[
    // Flush modes.
    ("Z_NO_FLUSH", Some(0)),
    ("Z_PARTIAL_FLUSH", Some(1)),
    ("Z_SYNC_FLUSH", Some(2)),
    ("Z_FULL_FLUSH", Some(3)),
    ("Z_FINISH", Some(4)),
    ("Z_BLOCK", Some(5)),
    // Return codes.
    ("Z_OK", Some(0)),
    ("Z_STREAM_END", Some(1)),
    ("Z_NEED_DICT", Some(2)),
    ("Z_ERRNO", Some(-1)),
    ("Z_STREAM_ERROR", Some(-2)),
    ("Z_DATA_ERROR", Some(-3)),
    ("Z_MEM_ERROR", Some(-4)),
    ("Z_BUF_ERROR", Some(-5)),
    ("Z_VERSION_ERROR", Some(-6)),
    // Compression levels and strategies.
    ("Z_NO_COMPRESSION", Some(0)),
    ("Z_BEST_SPEED", Some(1)),
    ("Z_BEST_COMPRESSION", Some(9)),
    ("Z_DEFAULT_COMPRESSION", Some(-1)),
    ("Z_FILTERED", Some(1)),
    ("Z_HUFFMAN_ONLY", Some(2)),
    ("Z_RLE", Some(3)),
    ("Z_FIXED", Some(4)),
    ("Z_DEFAULT_STRATEGY", Some(0)),
    ("ZLIB_VERNUM", Some(4880)),
    // The format ids Node's `create*` constructors take.
    ("DEFLATE", Some(1)),
    ("INFLATE", Some(2)),
    ("GZIP", Some(3)),
    ("GUNZIP", Some(4)),
    ("DEFLATERAW", Some(5)),
    ("INFLATERAW", Some(6)),
    ("UNZIP", Some(7)),
    // Window, chunk and memory-level bounds.
    ("Z_MIN_WINDOWBITS", Some(8)),
    ("Z_MAX_WINDOWBITS", Some(15)),
    ("Z_DEFAULT_WINDOWBITS", Some(15)),
    ("Z_MIN_CHUNK", Some(64)),
    ("Z_MAX_CHUNK", None),
    ("Z_DEFAULT_CHUNK", Some(16384)),
    ("Z_MIN_MEMLEVEL", Some(1)),
    ("Z_MAX_MEMLEVEL", Some(9)),
    ("Z_DEFAULT_MEMLEVEL", Some(8)),
    ("Z_MIN_LEVEL", Some(-1)),
    ("Z_MAX_LEVEL", Some(9)),
    ("Z_DEFAULT_LEVEL", Some(-1)),
];

/// The nine zlib return codes, as `zlib.codes` publishes them.
///
/// `codes` is Node's deprecated alias for `constants` and is *not* the same
/// table: it is these nine, in both directions, and nothing else. Measured on
/// v24.16.0 — `Object.keys(zlib.codes)` is eighteen names, and the numeric
/// keys map back to the names rather than repeating the numbers, so
/// `codes[0] === "Z_OK"` and `codes.Z_OK === 0`.
///
/// They are listed here rather than read out of `ZLIB_TABLE` because they are
/// a different *set*: `ZLIB_TABLE` also carries the flush modes, the
/// compression levels and the window bounds, none of which `codes` has. The
/// values themselves are the same numbers, and `the_codes_table_agrees_with_
/// constants` is what keeps the two from drifting.
const RETURN_CODES: &[(&str, i64)] = &[
    ("Z_OK", 0),
    ("Z_STREAM_END", 1),
    ("Z_NEED_DICT", 2),
    ("Z_ERRNO", -1),
    ("Z_STREAM_ERROR", -2),
    ("Z_DATA_ERROR", -3),
    ("Z_MEM_ERROR", -4),
    ("Z_BUF_ERROR", -5),
    ("Z_VERSION_ERROR", -6),
];

/// `zlib.codes`: the nine return codes, each published in both directions.
pub(crate) fn codes() -> Vec<(String, Value)> {
    let mut table = Vec::with_capacity(RETURN_CODES.len() * 2);
    for (name, value) in RETURN_CODES {
        table.push(((*name).to_string(), json!(value)));
        // The numeric key, spelled the way `Object.keys` spells an integer
        // property: `"-1"`, not `"-1.0"`.
        table.push((value.to_string(), json!(name)));
    }
    table
}

/// The zstd half of `zlib.constants`, every value read off `zstd-sys`.
///
/// Sixty-two names, against Node's sixty-three: `ZSTD_CLEVEL_DEFAULT` is
/// not a zstd constant but a value Node computes, and the host reaches
/// the same 3 through `zstd::DEFAULT_COMPRESSION_LEVEL`. Two of the rest
/// have no zstd counterpart either — `ZSTD_COMPRESS` /
/// `ZSTD_DECOMPRESS` are the binding's operation ids, not anything
/// `zstd.h` declares.
pub(crate) fn zstd_table() -> Vec<(&'static str, i64)> {
    use zsys::{
        ZSTD_EndDirective as End, ZSTD_ErrorCode as Err_, ZSTD_cParameter as C,
        ZSTD_dParameter as D, ZSTD_strategy as S,
    };
    vec![
        // Operation ids (Node's binding, not zstd's).
        ("ZSTD_COMPRESS", 10),
        ("ZSTD_DECOMPRESS", 11),
        // End directives.
        ("ZSTD_e_continue", End::ZSTD_e_continue as i64),
        ("ZSTD_e_flush", End::ZSTD_e_flush as i64),
        ("ZSTD_e_end", End::ZSTD_e_end as i64),
        // Match finders.
        ("ZSTD_fast", S::ZSTD_fast as i64),
        ("ZSTD_dfast", S::ZSTD_dfast as i64),
        ("ZSTD_greedy", S::ZSTD_greedy as i64),
        ("ZSTD_lazy", S::ZSTD_lazy as i64),
        ("ZSTD_lazy2", S::ZSTD_lazy2 as i64),
        ("ZSTD_btlazy2", S::ZSTD_btlazy2 as i64),
        ("ZSTD_btopt", S::ZSTD_btopt as i64),
        ("ZSTD_btultra", S::ZSTD_btultra as i64),
        ("ZSTD_btultra2", S::ZSTD_btultra2 as i64),
        // Decompression parameters.
        ("ZSTD_d_windowLogMax", D::ZSTD_d_windowLogMax as i64),
        // Compression parameters.
        ("ZSTD_c_compressionLevel", C::ZSTD_c_compressionLevel as i64),
        ("ZSTD_c_windowLog", C::ZSTD_c_windowLog as i64),
        ("ZSTD_c_hashLog", C::ZSTD_c_hashLog as i64),
        ("ZSTD_c_chainLog", C::ZSTD_c_chainLog as i64),
        ("ZSTD_c_searchLog", C::ZSTD_c_searchLog as i64),
        ("ZSTD_c_minMatch", C::ZSTD_c_minMatch as i64),
        ("ZSTD_c_targetLength", C::ZSTD_c_targetLength as i64),
        ("ZSTD_c_strategy", C::ZSTD_c_strategy as i64),
        (
            "ZSTD_c_enableLongDistanceMatching",
            C::ZSTD_c_enableLongDistanceMatching as i64,
        ),
        ("ZSTD_c_ldmHashLog", C::ZSTD_c_ldmHashLog as i64),
        ("ZSTD_c_ldmMinMatch", C::ZSTD_c_ldmMinMatch as i64),
        ("ZSTD_c_ldmBucketSizeLog", C::ZSTD_c_ldmBucketSizeLog as i64),
        ("ZSTD_c_ldmHashRateLog", C::ZSTD_c_ldmHashRateLog as i64),
        ("ZSTD_c_contentSizeFlag", C::ZSTD_c_contentSizeFlag as i64),
        ("ZSTD_c_checksumFlag", C::ZSTD_c_checksumFlag as i64),
        ("ZSTD_c_dictIDFlag", C::ZSTD_c_dictIDFlag as i64),
        ("ZSTD_c_nbWorkers", C::ZSTD_c_nbWorkers as i64),
        ("ZSTD_c_jobSize", C::ZSTD_c_jobSize as i64),
        ("ZSTD_c_overlapLog", C::ZSTD_c_overlapLog as i64),
        // Error codes: the values a caller compares, and the names
        // `zstd_error_code` answers with.
        ("ZSTD_error_no_error", Err_::ZSTD_error_no_error as i64),
        ("ZSTD_error_GENERIC", Err_::ZSTD_error_GENERIC as i64),
        (
            "ZSTD_error_prefix_unknown",
            Err_::ZSTD_error_prefix_unknown as i64,
        ),
        (
            "ZSTD_error_version_unsupported",
            Err_::ZSTD_error_version_unsupported as i64,
        ),
        (
            "ZSTD_error_frameParameter_unsupported",
            Err_::ZSTD_error_frameParameter_unsupported as i64,
        ),
        (
            "ZSTD_error_frameParameter_windowTooLarge",
            Err_::ZSTD_error_frameParameter_windowTooLarge as i64,
        ),
        (
            "ZSTD_error_corruption_detected",
            Err_::ZSTD_error_corruption_detected as i64,
        ),
        (
            "ZSTD_error_checksum_wrong",
            Err_::ZSTD_error_checksum_wrong as i64,
        ),
        (
            "ZSTD_error_literals_headerWrong",
            Err_::ZSTD_error_literals_headerWrong as i64,
        ),
        (
            "ZSTD_error_dictionary_corrupted",
            Err_::ZSTD_error_dictionary_corrupted as i64,
        ),
        (
            "ZSTD_error_dictionary_wrong",
            Err_::ZSTD_error_dictionary_wrong as i64,
        ),
        (
            "ZSTD_error_dictionaryCreation_failed",
            Err_::ZSTD_error_dictionaryCreation_failed as i64,
        ),
        (
            "ZSTD_error_parameter_unsupported",
            Err_::ZSTD_error_parameter_unsupported as i64,
        ),
        (
            "ZSTD_error_parameter_combination_unsupported",
            Err_::ZSTD_error_parameter_combination_unsupported as i64,
        ),
        (
            "ZSTD_error_parameter_outOfBound",
            Err_::ZSTD_error_parameter_outOfBound as i64,
        ),
        (
            "ZSTD_error_tableLog_tooLarge",
            Err_::ZSTD_error_tableLog_tooLarge as i64,
        ),
        (
            "ZSTD_error_maxSymbolValue_tooLarge",
            Err_::ZSTD_error_maxSymbolValue_tooLarge as i64,
        ),
        (
            "ZSTD_error_maxSymbolValue_tooSmall",
            Err_::ZSTD_error_maxSymbolValue_tooSmall as i64,
        ),
        (
            "ZSTD_error_stabilityCondition_notRespected",
            Err_::ZSTD_error_stabilityCondition_notRespected as i64,
        ),
        (
            "ZSTD_error_stage_wrong",
            Err_::ZSTD_error_stage_wrong as i64,
        ),
        (
            "ZSTD_error_init_missing",
            Err_::ZSTD_error_init_missing as i64,
        ),
        (
            "ZSTD_error_memory_allocation",
            Err_::ZSTD_error_memory_allocation as i64,
        ),
        (
            "ZSTD_error_workSpace_tooSmall",
            Err_::ZSTD_error_workSpace_tooSmall as i64,
        ),
        (
            "ZSTD_error_dstSize_tooSmall",
            Err_::ZSTD_error_dstSize_tooSmall as i64,
        ),
        (
            "ZSTD_error_srcSize_wrong",
            Err_::ZSTD_error_srcSize_wrong as i64,
        ),
        (
            "ZSTD_error_dstBuffer_null",
            Err_::ZSTD_error_dstBuffer_null as i64,
        ),
        (
            "ZSTD_error_noForwardProgress_destFull",
            Err_::ZSTD_error_noForwardProgress_destFull as i64,
        ),
        (
            "ZSTD_error_noForwardProgress_inputEmpty",
            Err_::ZSTD_error_noForwardProgress_inputEmpty as i64,
        ),
    ]
}

/// Every zstd parameter id a caller may put in `options.params`.
///
/// The install script refuses an id outside this set with Node's
/// `ERR_ZSTD_INVALID_PARAM`, so the valid set is the library's rather than
/// a list the script maintains beside it.
pub(crate) fn zstd_parameter_ids() -> Vec<i64> {
    zstd_table()
        .iter()
        .filter(|(name, _)| name.starts_with("ZSTD_c_") || name.starts_with("ZSTD_d_"))
        .map(|(_, value)| *value)
        .collect()
}

/// The one op this module adds: the data the install script needs once.
///
/// Everything here is a constant, so it is fetched at boot and read into
/// closures. A bridge round-trip per call to learn that the level bound is
/// `9` would be absurd.
pub(crate) fn params() -> Value {
    let mut constants: Vec<Value> = ZLIB_TABLE
        .iter()
        .map(|(name, value)| json!([name, value]))
        .collect();
    constants.extend(
        zstd_table()
            .into_iter()
            .map(|(name, value)| json!([name, value])),
    );
    json!({
        "levelMin": -1,
        "levelMax": 9,
        "crcMin": 0,
        "crcMax": 4294967295u64,
        "zstdCompressionLevelParam": ZSTD_COMPRESSION_LEVEL_PARAM,
        "zstdParameterIds": zstd_parameter_ids(),
        "constants": constants,
        // `codes` rides along with `constants` rather than costing a second
        // bridge round trip: the two are read at the same moment, by the same
        // install, and a host that had to ask twice for one module's tables
        // would be paying a call to learn a number it already had.
        "codes": codes(),
    })
}

/// Every `ZSTD_ErrorCode` variant, paired with the name Node reports.
///
/// Listed exhaustively so a zstd upgrade that adds a variant is a compile
/// error rather than a silent miss. The prose half comes from the
/// library, which is the whole reason this table is derived instead of
/// written out.
const ZSTD_ERROR_CODES: &[(&str, zsys::ZSTD_ErrorCode)] = &[
    (
        "ZSTD_error_no_error",
        zsys::ZSTD_ErrorCode::ZSTD_error_no_error,
    ),
    (
        "ZSTD_error_GENERIC",
        zsys::ZSTD_ErrorCode::ZSTD_error_GENERIC,
    ),
    (
        "ZSTD_error_prefix_unknown",
        zsys::ZSTD_ErrorCode::ZSTD_error_prefix_unknown,
    ),
    (
        "ZSTD_error_version_unsupported",
        zsys::ZSTD_ErrorCode::ZSTD_error_version_unsupported,
    ),
    (
        "ZSTD_error_frameParameter_unsupported",
        zsys::ZSTD_ErrorCode::ZSTD_error_frameParameter_unsupported,
    ),
    (
        "ZSTD_error_frameParameter_windowTooLarge",
        zsys::ZSTD_ErrorCode::ZSTD_error_frameParameter_windowTooLarge,
    ),
    (
        "ZSTD_error_corruption_detected",
        zsys::ZSTD_ErrorCode::ZSTD_error_corruption_detected,
    ),
    (
        "ZSTD_error_checksum_wrong",
        zsys::ZSTD_ErrorCode::ZSTD_error_checksum_wrong,
    ),
    (
        "ZSTD_error_literals_headerWrong",
        zsys::ZSTD_ErrorCode::ZSTD_error_literals_headerWrong,
    ),
    (
        "ZSTD_error_dictionary_corrupted",
        zsys::ZSTD_ErrorCode::ZSTD_error_dictionary_corrupted,
    ),
    (
        "ZSTD_error_dictionary_wrong",
        zsys::ZSTD_ErrorCode::ZSTD_error_dictionary_wrong,
    ),
    (
        "ZSTD_error_dictionaryCreation_failed",
        zsys::ZSTD_ErrorCode::ZSTD_error_dictionaryCreation_failed,
    ),
    (
        "ZSTD_error_parameter_unsupported",
        zsys::ZSTD_ErrorCode::ZSTD_error_parameter_unsupported,
    ),
    (
        "ZSTD_error_parameter_combination_unsupported",
        zsys::ZSTD_ErrorCode::ZSTD_error_parameter_combination_unsupported,
    ),
    (
        "ZSTD_error_parameter_outOfBound",
        zsys::ZSTD_ErrorCode::ZSTD_error_parameter_outOfBound,
    ),
    (
        "ZSTD_error_tableLog_tooLarge",
        zsys::ZSTD_ErrorCode::ZSTD_error_tableLog_tooLarge,
    ),
    (
        "ZSTD_error_maxSymbolValue_tooLarge",
        zsys::ZSTD_ErrorCode::ZSTD_error_maxSymbolValue_tooLarge,
    ),
    (
        "ZSTD_error_maxSymbolValue_tooSmall",
        zsys::ZSTD_ErrorCode::ZSTD_error_maxSymbolValue_tooSmall,
    ),
    (
        "ZSTD_error_stabilityCondition_notRespected",
        zsys::ZSTD_ErrorCode::ZSTD_error_stabilityCondition_notRespected,
    ),
    (
        "ZSTD_error_stage_wrong",
        zsys::ZSTD_ErrorCode::ZSTD_error_stage_wrong,
    ),
    (
        "ZSTD_error_init_missing",
        zsys::ZSTD_ErrorCode::ZSTD_error_init_missing,
    ),
    (
        "ZSTD_error_memory_allocation",
        zsys::ZSTD_ErrorCode::ZSTD_error_memory_allocation,
    ),
    (
        "ZSTD_error_workSpace_tooSmall",
        zsys::ZSTD_ErrorCode::ZSTD_error_workSpace_tooSmall,
    ),
    (
        "ZSTD_error_dstSize_tooSmall",
        zsys::ZSTD_ErrorCode::ZSTD_error_dstSize_tooSmall,
    ),
    (
        "ZSTD_error_srcSize_wrong",
        zsys::ZSTD_ErrorCode::ZSTD_error_srcSize_wrong,
    ),
    (
        "ZSTD_error_dstBuffer_null",
        zsys::ZSTD_ErrorCode::ZSTD_error_dstBuffer_null,
    ),
    (
        "ZSTD_error_noForwardProgress_destFull",
        zsys::ZSTD_ErrorCode::ZSTD_error_noForwardProgress_destFull,
    ),
    (
        "ZSTD_error_noForwardProgress_inputEmpty",
        zsys::ZSTD_ErrorCode::ZSTD_error_noForwardProgress_inputEmpty,
    ),
];

/// Prose to code name, built by asking the library what each code prints.
///
/// The direction matters. `ZSTD_getErrorName` takes a *result* code, not an
/// error code, and zstd distinguishes the two by magnitude: anything above
/// `ZSTD_ERROR_MAXCODE` is an encoded error whose code is the two's
/// complement. So the library will name error `N` for the value
/// `(0 - N) as usize`, and this table is that question asked once per
/// variant rather than the seven hand-written strings the prelude's
/// predecessor matched.
///
/// A crate that only exposed the result direction would force the strings
/// back in by hand; it exposes this one, so they are not written here.
static ZSTD_ERROR_PROSE: LazyLock<Vec<(&'static str, &'static str)>> = LazyLock::new(|| {
    ZSTD_ERROR_CODES
        .iter()
        .map(|(name, code)| {
            let encoded = (0i64 - *code as i64) as usize;
            (*name, zstd::zstd_safe::get_error_name(encoded))
        })
        .collect()
});

/// The `ZSTD_error_*` code name for a `ZSTD_getErrorName()` message.
pub(crate) fn zstd_error_code(message: &str) -> &'static str {
    ZSTD_ERROR_PROSE
        .iter()
        .find(|(_, prose)| *prose == message)
        .map(|(name, _)| *name)
        .unwrap_or("ZSTD_error_GENERIC")
}

/// The object the host publishes at boot.
///
/// All the validation lives here rather than in Rust because every one of
/// these errors has to render the value that failed — `Received type
/// string ('3')` needs `typeof` and `String(value)` — and a Rust op only
/// ever sees JSON, where the number `3` and the string `"3"` are the same
/// number and a `Date` has already lost its class. The bytes cross the
/// bridge; the judgement stays where the value is.
const INSTALL_SCRIPT: &str = concat!(
    r#"
(() => {
  const call = (op, args) => globalThis.__pi_node_call(op, args);
  const BufferCtor = globalThis.__pi_virtual_modules["node:buffer"].Buffer;
  const P = call("zlib.params", {});

  /**
   * Bytes as base64, which is how every codec op below receives its input.
   *
   * A function rather than a `Buffer` static because Node publishes twelve
   * statics and this would be a thirteenth, and
   * `Object.getOwnPropertyNames(Buffer)` is a thing extensions read. The
   * prelude's own hop out of `node:fs` is `__pi_buffer_to_base64` for the
   * same reason.
   */
  function toBase64(data) {
    return BufferCtor.from(data).toString("base64");
  }

  // -- Node's "Received ..." renderer ---------------------------------------
  // Measured against v24.16.0. These strings are the module's only
  // user-visible contract, so the shape is the feature.
  function describe(value) {
    if (value === null) return "null";
    const type = typeof value;
    if (type === "undefined") return "undefined";
    if (type === "function") return value.name ? "function " + value.name : "function ";
    if (type === "object") {
      const name = value.constructor && value.constructor.name;
      return name ? "an instance of " + name : "an instance of Object";
    }
    // number, string, boolean, symbol, bigint: the type and the value,
    // the value rendered the way `inspect` renders it.
    return "type " + type + " (" + inspectValue(value) + ")";
  }

  function inspectValue(value) {
    if (typeof value === "string") {
      let quote = "'";
      if (value.indexOf("'") !== -1) {
        quote = value.indexOf('"') === -1 ? '"' : value.indexOf("`") === -1 ? "`" : "'";
      }
      const body = value
        .replace(/\\/g, "\\\\")
        .replace(/\n/g, "\\n")
        .replace(/\r/g, "\\r")
        .replace(/\t/g, "\\t")
        .split(quote)
        .join("\\" + quote);
      return quote + body + quote;
    }
    if (typeof value === "symbol") return value.toString();
    if (typeof value === "bigint") return String(value) + "n";
    return String(value);
  }

  // Node renders a number in an error message with digit separators once
  // it is big enough to read better that way (`1e10` prints as
  // `10_000_000_000`). Below the threshold plain `String(value)` is
  // exactly what Node prints, which covers every value a caller can
  // plausibly pass — `crc32`'s whole valid range is under 2^32, and a
  // `level` of 1e10 is already a bug the RangeError reports correctly.
  // The exotic exponential grouping Node uses above 1e21 (`1_.5e_+21`) is
  // not reproduced; the error and its code are.
  function numberText(value) {
    if (!isFinite(value) || Math.abs(value) < 1e10) return String(value);
    const negative = value < 0;
    const text = String(Math.abs(value));
    if (text.indexOf("e") !== -1) return String(value);
    const dot = text.indexOf(".");
    const whole = dot === -1 ? text : text.slice(0, dot);
    const rest = dot === -1 ? "" : text.slice(dot);
    const grouped = whole.replace(/\B(?=(\d{3})+(?!\d))/g, "_");
    return (negative ? "-" : "") + grouped + rest;
  }

  function invalidArgType(message) {
    const err = new TypeError(message);
    err.code = "ERR_INVALID_ARG_TYPE";
    return err;
  }

  function outOfRange(message) {
    const err = new RangeError(message);
    err.code = "ERR_OUT_OF_RANGE";
    return err;
  }

  // -- the byte argument ----------------------------------------------------
  // Node's gate, measured: a string (read as UTF-8), a Buffer, any
  // TypedArray, a DataView, an ArrayBuffer — and nothing else. A plain
  // Array is NOT accepted, even though `Buffer.from` takes one, which is
  // the hole the prelude fell through.
  //
  // `crc32` names its argument "data" and leaves ArrayBuffer out of the
  // message; everything else names it "buffer" and does not.
  function byteArgument(name, value, message, allowArrayBuffer) {
    if (typeof value === "string") return BufferCtor.from(value, "utf8");
    if (value instanceof ArrayBuffer) {
      if (!allowArrayBuffer) {
        throw invalidArgType('The "' + name + '" argument must be of type ' + message + ". Received " + describe(value));
      }
      return new Uint8Array(value);
    }
    if (ArrayBuffer.isView(value)) {
      return new Uint8Array(value.buffer, value.byteOffset, value.byteLength);
    }
    throw invalidArgType('The "' + name + '" argument must be of type ' + message + ". Received " + describe(value));
  }

  const BUFFER_KINDS = "string or an instance of Buffer, TypedArray, DataView, or ArrayBuffer";
  const DATA_KINDS = "string or an instance of Buffer, TypedArray, or DataView";

  function bufferArg(value) {
    return byteArgument("buffer", value, BUFFER_KINDS, true);
  }

  // -- options.level, for the gzip/deflate family ---------------------------
  // Measured, in this order:
  //   1. it must be of *type* number (a numeric string is ERR_INVALID_ARG_TYPE)
  //   2. it must be finite       (Infinity is ERR_OUT_OF_RANGE)
  //   3. the RAW value must lie in -1..=9 — so -1.5 is out of range even
  //      though truncating it would land on the in-range -1
  //   4. NaN is accepted and means zlib's default
  //   5. anything else truncates TOWARD ZERO, so -0.5 compresses as level 0
  // A non-object `options`, and an absent or undefined `level`, mean the
  // same as passing no options at all.
  function compressionLevel(options) {
    if (options === undefined || options === null || typeof options !== "object") return undefined;
    const level = options.level;
    // Only `undefined` means "no level": `null` is a TypeError on Node,
    // which is a distinction the `level === null` shortcut loses.
    if (level === undefined) return undefined;
    if (typeof level !== "number") {
      throw invalidArgType('The "options.level" property must be of type number. Received ' + describe(level));
    }
    if (level !== level) return undefined; // NaN: zlib's default, not a failure.
    if (!isFinite(level)) {
      throw outOfRange('The value of "options.level" is out of range. It must be a finite number. Received ' + numberText(level));
    }
    if (level < P.levelMin || level > P.levelMax) {
      throw outOfRange(
        'The value of "options.level" is out of range. It must be >= ' + P.levelMin +
          " and <= " + P.levelMax + ". Received " + numberText(level),
      );
    }
    return Math.trunc(level) || 0;
  }

  // -- options.params, for the zstd family ----------------------------------
  // Measured: `options.level` is IGNORED here (only `options.params`
  // reaches zstdCompressSync), every value in the bag must be a number, an
  // id outside zstd's parameter set is ERR_ZSTD_INVALID_PARAM, and a value
  // the backend will not take is ERR_ZLIB_INITIALIZATION_FAILED.
  //
  // This backend is level-only: it honours ZSTD_c_compressionLevel and
  // accepts the rest without applying them. A frame produced that way is
  // still a valid, decompressible zstd frame — the parameters left alone
  // change the frame's window declaration and ratio, not whether anything
  // can read it — so refusing the call would be a worse divergence than
  // the one. `docs/NODE_BUILTINS.md` records it.
  function zstdParams(options) {
    if (options === undefined || options === null || typeof options !== "object") return undefined;
    const params = options.params;
    if (params === undefined || params === null) return undefined;
    let level;
    for (const key of Object.keys(params)) {
      const value = params[key];
      // Measured: a number **or a boolean** is accepted, and so is NaN
      // and an infinity — all four answer the default frame. A string, an
      // object, an array, a bigint, null and undefined are TypeErrors.
      if (typeof value !== "number" && typeof value !== "boolean") {
        throw invalidArgType('The "options.params[key]" property must be of type number. Received ' + describe(value));
      }
      const id = Number(key);
      if (P.zstdParameterIds.indexOf(id) === -1) {
        const err = new RangeError(id + " is not a valid zstd parameter");
        err.code = "ERR_ZSTD_INVALID_PARAM";
        throw err;
      }
      // A value that is not a finite number cannot be sent through the
      // JSON envelope at all (serde_json has no NaN or Infinity), and
      // Node's answer for every one of them is the default frame, so
      // "leave the level unset" is not an approximation here — it is the
      // same answer.
      if (id === P.zstdCompressionLevelParam && typeof value === "number" && isFinite(value)) {
        level = Math.trunc(value);
      }
    }
    return level;
  }

  // -- the shared codec shape -----------------------------------------------
  function codecCall(op, data, options, pick) {
    const args = { base64: toBase64(data) };
    const level = pick(options);
    if (level !== undefined) args.level = level;
    return BufferCtor.from(call(op, args).base64, "base64");
  }

  function decodeCall(op, data) {
    return BufferCtor.from(call(op, { base64: toBase64(data) }).base64, "base64");
  }

  function deflateSync(data, options) {
    return codecCall("zlib.deflate", bufferArg(data), options, compressionLevel);
  }
  function inflateSync(data) {
    return decodeCall("zlib.inflate", bufferArg(data));
  }
  function deflateRawSync(data, options) {
    return codecCall("zlib.deflateRaw", bufferArg(data), options, compressionLevel);
  }
  function inflateRawSync(data) {
    return decodeCall("zlib.inflateRaw", bufferArg(data));
  }
  function gzipSync(data, options) {
    return codecCall("zlib.gzip", bufferArg(data), options, compressionLevel);
  }
  function gunzipSync(data) {
    return decodeCall("zlib.gunzip", bufferArg(data));
  }
  function zstdCompressSync(data, options) {
    return codecCall("zlib.zstdCompress", bufferArg(data), options, zstdParams);
  }
  function zstdDecompressSync(data) {
    return decodeCall("zlib.zstdDecompress", bufferArg(data));
  }
  function brotliCompressSync(data, options) {
    return codecCall("zlib.brotliCompress", bufferArg(data), options, brotliParams);
  }
  function brotliDecompressSync(data) {
    return decodeCall("zlib.brotliDecompress", bufferArg(data));
  }

  /**
   * The two Brotli knobs the host codec has, read out of `options.params`.
   *
   * Node carries them as entries of one bag keyed by `BROTLI_PARAM_*`
   * constants; the op takes `quality` and `lgwin` by name. `BROTLI_PARAM_MODE`
   * (generic / text / font) has no equivalent in this codec and is **refused
   * by name** rather than ignored: a caller that asked for text mode and got
   * generic would have no way to tell.
   */
  function brotliParams(options) {
    if (options === undefined || options === null || typeof options !== "object") return undefined;
    const params = options.params;
    if (params === undefined || params === null) return undefined;
    const out = {};
    for (const key of Object.keys(params)) {
      const value = params[key];
      if (typeof value !== "number" && typeof value !== "boolean") {
        throw invalidArgType(
          'The "options.params[key]" property must be of type number. Received ' + describe(value),
        );
      }
      const id = Number(key);
      if (id === 1) out.quality = Number(value);
      else if (id === 2) out.lgwin = Number(value);
      else if (id === 0) {
        throw errorWith(
          Error,
          "BROTLI_PARAM_MODE is not supported by this host's brotli codec",
          "ERR_BROTLI_INVALID_PARAM",
        );
      } else {
        throw errorWith(
          Error,
          "Unknown Brotli parameter: " + String(id),
          "ERR_BROTLI_INVALID_PARAM",
        );
      }
    }
    return out;
  }

  // -- crc32 ----------------------------------------------------------------
  // The second argument is the previous (finalised) CRC, so a chained
  // call continues the same stream. Node validates it type, then integer,
  // then range — which is why `-1` (an integer) is a range error while
  // `1.5` (in range) is an integer error. The prelude did
  // `Number(value) >>> 0` and accepted every one of them.
  function crc32(data, value) {
    const bytes = byteArgument("data", data, DATA_KINDS, false);
    const args = { base64: toBase64(bytes) };
    // Again: only `undefined` means "no seed value". `crc32(data, null)`
    // is a TypeError on Node.
    if (value !== undefined) {
      if (typeof value !== "number") {
        throw invalidArgType('The "value" argument must be of type number. Received ' + describe(value));
      }
      if (!Number.isInteger(value)) {
        throw outOfRange('The value of "value" is out of range. It must be an integer. Received ' + numberText(value));
      }
      if (value < P.crcMin || value > P.crcMax) {
        throw outOfRange(
          'The value of "value" is out of range. It must be >= ' + P.crcMin +
            " && <= " + P.crcMax + ". Received " + numberText(value),
        );
      }
      args.value = value;
    }
    return call("zlib.crc32", args).value >>> 0;
  }

  const constants = {};
  for (const entry of P.constants) constants[entry[0]] = entry[1];

  // `zlib.codes` is Node's deprecated alias table, and it is a different
  // table rather than the same one: the nine return codes and nothing else,
  // each published in both directions (`codes.Z_OK === 0` and
  // `codes[0] === "Z_OK"`). Frozen on Node, and frozen here — a caller that
  // writes to it in sloppy mode is not going to get a silent divergence.
  const codes = {};
  for (const entry of P.codes) codes[entry[0]] = entry[1];
  Object.freeze(codes);

  // `unzipSync` reads a zlib *or* a gzip stream, so it is not an alias for
  // `inflateSync` even though on a zlib stream the two agree byte for byte:
  // Node keeps them as separate function objects (`zlib.unzipSync !==
  // zlib.inflateSync`), and an extension that sniffs the container before
  // choosing between them needs the one that accepts both.
  function unzipSync(data) {
    const bytes = bufferArg(data);
    // The two bytes of the gzip magic, or nothing: a stream shorter than that
    // has no container to be recognised as, so it is handed to the zlib
    // decoder and the codec reports whatever is actually wrong with it —
    // which is what Node does, and is why `unzipSync` of three bytes is
    // Z_BUF_ERROR rather than a complaint about the magic.
    if (bytes.length >= 2 && bytes[0] === 0x1f && bytes[1] === 0x8b) {
      return decodeCall("zlib.gunzip", bytes);
    }
    return decodeCall("zlib.inflate", bytes);
  }

  const mod = {
    zstdCompressSync: zstdCompressSync,
    brotliCompressSync: brotliCompressSync,
    brotliDecompressSync: brotliDecompressSync,
    zstdDecompressSync: zstdDecompressSync,
    deflateSync: deflateSync,
    inflateSync: inflateSync,
    deflateRawSync: deflateRawSync,
    inflateRawSync: inflateRawSync,
    gzipSync: gzipSync,
    gunzipSync: gunzipSync,
    crc32: crc32,
    constants: constants,
    codes: codes,
    unzipSync: unzipSync,
  };
  mod.default = mod;
  // The streaming half reads this rather than re-deriving the rules. The
  // level contract above is measured against Node, and a second copy of it
  // would be a second thing to keep true — the two paths have to accept and
  // reject exactly the same values or `gzipSync(b, {level})` and
  // `createGzip({level})` disagree on the same option.
  //
  // Non-enumerable, so reading it does not make it a name in
  // `Object.keys(zlib)`, which Node's does not have. Same trick the `net`
  // fragment uses for `default`.
  Object.defineProperty(mod, "__pi_compressionLevel", {
    value: compressionLevel, enumerable: false,
  });
  // Deliberately not frozen — see the note above `globalThis.__pi_virtual_modules`.
  globalThis.__pi_virtual_modules["node:zlib"] = mod;
  globalThis.__pi_virtual_modules["zlib"] = mod;
})();
"#,
    // The streaming half is a second IIFE over the module object the
    // first one published, because the eleven `Transform` classes are a
    // real class hierarchy with three hooks and a prototype chain — the
    // same reason `node:net` and `node:stream` keep theirs in a file.
    // Running second rather than being merged in is what lets it read
    // `compressionLevel` off the module instead of re-deriving the rules.
    "(() => {\n",
    include_str!("../../../runtime/zlib-stream-module.js"),
    "\n})();\n",
);

#[cfg(test)]
mod tests {
    use super::*;

    /// One `codes` value as the probe spells it: a number as its shortest
    /// decimal form, a name as itself.
    fn render_code_value(value: &Value) -> String {
        match value {
            Value::Number(number) => number.to_string(),
            Value::String(name) => name.clone(),
            other => other.to_string(),
        }
    }

    /// Node's own zstd constants, recorded from v24.16.0. The zstd half
    /// is the part that must come from the library: these are the numbers
    /// `zstd-sys` declares, transcribed so a disagreement between the two
    /// is a build failure rather than a wrong constant at runtime.
    const NODE_ZSTD_CONSTANTS: &[(&str, i64)] = &[
        ("ZSTD_DECOMPRESS", 11),
        ("ZSTD_COMPRESS", 10),
        ("ZSTD_e_continue", 0),
        ("ZSTD_e_flush", 1),
        ("ZSTD_e_end", 2),
        ("ZSTD_fast", 1),
        ("ZSTD_dfast", 2),
        ("ZSTD_greedy", 3),
        ("ZSTD_lazy", 4),
        ("ZSTD_lazy2", 5),
        ("ZSTD_btlazy2", 6),
        ("ZSTD_btopt", 7),
        ("ZSTD_btultra", 8),
        ("ZSTD_btultra2", 9),
        ("ZSTD_d_windowLogMax", 100),
        ("ZSTD_c_compressionLevel", 100),
        ("ZSTD_c_windowLog", 101),
        ("ZSTD_c_hashLog", 102),
        ("ZSTD_c_chainLog", 103),
        ("ZSTD_c_searchLog", 104),
        ("ZSTD_c_minMatch", 105),
        ("ZSTD_c_targetLength", 106),
        ("ZSTD_c_strategy", 107),
        ("ZSTD_c_enableLongDistanceMatching", 160),
        ("ZSTD_c_ldmHashLog", 161),
        ("ZSTD_c_ldmMinMatch", 162),
        ("ZSTD_c_ldmBucketSizeLog", 163),
        ("ZSTD_c_ldmHashRateLog", 164),
        ("ZSTD_c_contentSizeFlag", 200),
        ("ZSTD_c_checksumFlag", 201),
        ("ZSTD_c_dictIDFlag", 202),
        ("ZSTD_c_nbWorkers", 400),
        ("ZSTD_c_jobSize", 401),
        ("ZSTD_c_overlapLog", 402),
        ("ZSTD_error_no_error", 0),
        ("ZSTD_error_GENERIC", 1),
        ("ZSTD_error_prefix_unknown", 10),
        ("ZSTD_error_version_unsupported", 12),
        ("ZSTD_error_frameParameter_unsupported", 14),
        ("ZSTD_error_frameParameter_windowTooLarge", 16),
        ("ZSTD_error_corruption_detected", 20),
        ("ZSTD_error_checksum_wrong", 22),
        ("ZSTD_error_literals_headerWrong", 24),
        ("ZSTD_error_dictionary_corrupted", 30),
        ("ZSTD_error_dictionary_wrong", 32),
        ("ZSTD_error_dictionaryCreation_failed", 34),
        ("ZSTD_error_parameter_unsupported", 40),
        ("ZSTD_error_parameter_combination_unsupported", 41),
        ("ZSTD_error_parameter_outOfBound", 42),
        ("ZSTD_error_tableLog_tooLarge", 44),
        ("ZSTD_error_maxSymbolValue_tooLarge", 46),
        ("ZSTD_error_maxSymbolValue_tooSmall", 48),
        ("ZSTD_error_stabilityCondition_notRespected", 50),
        ("ZSTD_error_stage_wrong", 60),
        ("ZSTD_error_init_missing", 62),
        ("ZSTD_error_memory_allocation", 64),
        ("ZSTD_error_workSpace_tooSmall", 66),
        ("ZSTD_error_dstSize_tooSmall", 70),
        ("ZSTD_error_srcSize_wrong", 72),
        ("ZSTD_error_dstBuffer_null", 74),
        ("ZSTD_error_noForwardProgress_destFull", 80),
        ("ZSTD_error_noForwardProgress_inputEmpty", 82),
    ];

    #[test]
    fn the_zstd_constants_are_the_librarys() {
        let table = zstd_table();
        for (name, expected) in NODE_ZSTD_CONSTANTS {
            let actual = table
                .iter()
                .find(|(candidate, _)| candidate == name)
                .map(|(_, value)| *value);
            assert_eq!(actual, Some(*expected), "`{name}` disagrees with Node");
        }
        // The one zstd number that is not a constant: Node's
        // `ZSTD_CLEVEL_DEFAULT` and the host's default level are the same
        // value, reached through the crate's own accessor.
        assert_eq!(zstd::DEFAULT_COMPRESSION_LEVEL, 3);
    }

    #[test]
    fn the_error_table_covers_every_code() {
        // The point of deriving the table from `ZSTD_ErrorCode` is that
        // nothing falls through to GENERIC: every code the constants table
        // publishes must resolve from the library's own prose.
        for (name, value) in zstd_table() {
            if !name.starts_with("ZSTD_error_") {
                continue;
            }
            let encoded = (0i64 - value) as usize;
            let prose = zstd::zstd_safe::get_error_name(encoded);
            assert_eq!(
                zstd_error_code(prose),
                name,
                "`{name}` (prose `{prose}`) does not resolve through the error table"
            );
        }
        // And the two tables cannot disagree about which codes exist.
        assert_eq!(ZSTD_ERROR_CODES.len(), 28);
    }

    #[test]
    fn an_unknown_prose_still_answers_generic() {
        assert_eq!(zstd_error_code("not a zstd message"), "ZSTD_error_GENERIC");
    }

    #[test]
    fn the_parameter_ids_are_the_zstd_parameter_set() {
        // The install script refuses anything outside this list with
        // Node's ERR_ZSTD_INVALID_PARAM, so it has to be exactly the ids
        // `zstd.h` declares as cParameters and dParameters.
        let ids = zstd_parameter_ids();
        assert_eq!(ids.len(), 20);
        assert!(ids.contains(&ZSTD_COMPRESSION_LEVEL_PARAM));
        assert_eq!(ZSTD_COMPRESSION_LEVEL_PARAM, 100);
        // Measured: 999 is refused by Node, 101 is accepted.
        assert!(!ids.contains(&999));
        assert!(ids.contains(&101));
    }

    /// `codes` and `constants` are two tables in one module, and a number
    /// that is right in one and wrong in the other is the kind of thing that
    /// only shows up in a caller's `err.code === zlib.codes.Z_DATA_ERROR`.
    /// So the nine are checked against `constants` rather than trusted, and
    /// against Node's recorded table rather than against this file.
    #[test]
    fn the_codes_table_agrees_with_constants_and_with_node() {
        let published = codes();
        assert_eq!(published.len(), RETURN_CODES.len() * 2);
        for (name, value) in RETURN_CODES {
            let entry = ZLIB_TABLE
                .iter()
                .find(|(published_name, _)| *published_name == *name)
                .unwrap_or_else(|| panic!("`constants` does not publish `{name}`"));
            assert_eq!(
                entry.1,
                Some(*value),
                "`codes` and `constants` disagree on `{name}`"
            );
            // Both directions, because that is the whole shape of the table.
            assert_eq!(
                published
                    .iter()
                    .find(|(key, _)| key == name)
                    .map(|(_, v)| v),
                Some(&json!(value)),
                "`codes.{name}`"
            );
            assert_eq!(
                published
                    .iter()
                    .find(|(key, _)| key == &value.to_string())
                    .map(|(_, v)| v),
                Some(&json!(name)),
                "`codes[{value}]`"
            );
        }
        // And against Node's recorded table. The probe joins the table the
        // way `Object.keys` orders it — integer-like keys ascending, then
        // the names — so comparing the joined string checks three things at
        // once: the name set, the numeric key spelling (`"-1"`, never
        // `"-1.0"`), and both directions of every pair.
        let node: serde_json::Value =
            serde_json::from_str(include_str!("../../../tests/fixtures/zlib_node.json"))
                .expect("the recorded Node baseline parses");
        let recorded = node["shape"]["codes"]
            .as_str()
            .expect("`shape.codes` is the joined table the probe recorded");
        let mut ours: Vec<String> = published
            .iter()
            .map(|(key, value)| format!("{key}:{}", render_code_value(value)))
            .collect();
        ours.sort();
        assert_eq!(
            ours.join(","),
            recorded,
            "the host's `zlib.codes` table is not Node's"
        );
    }

    #[test]
    fn the_export_list_matches_the_script() {
        for name in EXPORTS {
            assert!(
                INSTALL_SCRIPT.contains(&format!("{name}:")),
                "`{name}` is exported but the install script does not publish it"
            );
        }
        // Nine synchronous entry points plus `unzipSync`, `constants` and
        // `codes`; the gzip/deflate streaming names; the Brotli and zstd
        // families; and the bare factory aliases. The count is the assertion
        // that a name is not added to one list and forgotten in the other.
        assert_eq!(EXPORTS.len(), 47);
    }

    #[test]
    fn the_zlib_table_reports_node_s_null_max_chunk() {
        // `None` is the table's spelling of a JSON `null`, which is what
        // Node publishes: `Z_MAX_CHUNK` is
        // `1 << (sizeof(unsigned long) >> 3)`, which does not fit the
        // 32-bit field the binding uses.
        let entry = ZLIB_TABLE
            .iter()
            .find(|(name, _)| *name == "Z_MAX_CHUNK")
            .expect("`Z_MAX_CHUNK` is in the table");
        assert_eq!(entry.1, None);
        assert!(params()["constants"]
            .as_array()
            .expect("the table is an array")
            .iter()
            .any(|entry| entry[0] == json!("Z_MAX_CHUNK") && entry[1].is_null()));
    }

    #[test]
    fn the_table_agrees_with_node_s_own_values() {
        // The strongest form of "the constants are the library's": read
        // Node's recorded `zlib.constants` and check every name this host
        // publishes carries the same value there. A zstd upgrade that
        // moves a number fails here rather than at a call site, and a name
        // invented rather than transcribed fails on the lookup.
        let node: serde_json::Value = serde_json::from_str(include_str!(
            "../../../tests/fixtures/zlib_node_constants.json"
        ))
        .expect("the recorded Node constants parse");
        let mut checked = 0usize;
        for entry in params()["constants"]
            .as_array()
            .expect("the table is an array")
            .iter()
        {
            let name = entry[0].as_str().expect("every entry has a name");
            let theirs = node
                .get(name)
                .unwrap_or_else(|| panic!("Node does not publish `{name}`"));
            assert_eq!(&entry[1], theirs, "`{name}`");
            checked += 1;
        }
        assert_eq!(checked, ZLIB_TABLE.len() + zstd_table().len());
    }
}
