//! `node:zlib`'s gzip / deflate family, on top of `flate2`.
//!
//! `packages/coding-agent/test/tool-result-images.test.ts` builds PNG `IDAT`
//! chunks with `deflateSync` + `crc32`, and
//! `packages/coding-agent/examples/extensions/doom-overlay/wad-finder.ts`
//! inflates a downloaded WAD with `gunzipSync`, so this family is part of the
//! extension surface.
//!
//! The DEFLATE core is `flate2` (whose default `rust_backend` is
//! `miniz_oxide`, the implementation Firefox ships) and the gzip trailer's
//! CRC-32/ISIZE is `crc32fast`. What stays here is the part that is *not* an
//! algorithm: the container staging measured against Node v24.16.0, and the
//! `Z_DATA_ERROR` / `Z_BUF_ERROR` / `Z_STREAM_ERROR` codes an extension
//! branches on.
//!
//! Staging is kept local for a concrete reason. Node reports the *first*
//! thing wrong with an input, in zlib's order, and extensions depend on it:
//! `inflateSync(Buffer.from([0x00, 0x00]))` is `Z_DATA_ERROR
//! "incorrect header check"` while `Buffer.from([0x78, 0x00])` is
//! `Z_BUF_ERROR "unexpected end of file"`, and `gunzipSync("hello")` is
//! `Z_DATA_ERROR` even though five bytes is shorter than a gzip header. A
//! decoder that reported its own first failure would answer
//! `"unknown compression method"` for the first case and a buffer error for
//! the third. So the header is validated here, in zlib's order, and only
//! then is the deflate body handed to `flate2`.
//!
//! Layout:
//!
//! * [`inflate_raw`] / [`deflate_raw`] — a raw DEFLATE stream (no wrapper).
//! * [`zlib_decompress`] / [`zlib_compress`] — the `Zlib` wrapper used by
//!   `deflateSync` / `inflateSync` (2-byte header + Adler-32 trailer).
//! * [`gzip_decompress`] / [`gzip_compress`] — the `gzip` wrapper used by
//!   `gzipSync` / `gunzipSync` (10-byte header with optional fields +
//!   CRC-32/ISIZE trailer).
//! * [`crc32`] — the `zlib.crc32` surface, shared with the gzip trailer.
//!
//! The decoder's output ceiling ([`MAX_DECOMPRESSED_SIZE`]) is enforced by
//! reading through `take(limit + 1)` rather than trusting the stream: a
//! stored block declares its length before its bytes, and a DEFLATE stream
//! is bounded only by its 32 KiB window, so a 1 KB request can legally
//! expand past a gigabyte.

use std::io::{Read as _, Write as _};

use flate2::read::{DeflateDecoder, ZlibDecoder};
use flate2::write::{DeflateEncoder, ZlibEncoder};
use flate2::{Compression, GzBuilder};

/// Ceiling on the decoded size of a single `node:zlib` call.
///
/// DEFLATE's ratio is bounded only by the 32 KiB window, so a 1 KB request
/// can legally expand past a gigabyte. Extensions decompress content they did
/// not author — a fetched tarball, a model response, a file another extension
/// wrote — so the limit has to be enforced here rather than assumed.
pub(crate) const MAX_DECOMPRESSED_SIZE: usize = 256 * 1024 * 1024;

/// Error codes mirror Node's `zlib` codes so the shim surfaces the same
/// `err.code` strings extensions branch on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ZlibError {
    pub code: &'static str,
    pub message: String,
}

impl ZlibError {
    /// `Z_DATA_ERROR` — malformed stream, bad checksum, invalid codes.
    pub(crate) fn data(message: impl Into<String>) -> Self {
        Self {
            code: "Z_DATA_ERROR",
            message: message.into(),
        }
    }

    /// `Z_BUF_ERROR` — the input ended before the stream finished.
    pub(crate) fn buf(message: impl Into<String>) -> Self {
        Self {
            code: "Z_BUF_ERROR",
            message: message.into(),
        }
    }

    /// `Z_STREAM_ERROR` — bad arguments / unsupported shape.
    pub(crate) fn stream(message: impl Into<String>) -> Self {
        Self {
            code: "Z_STREAM_ERROR",
            message: message.into(),
        }
    }
}

// ---------------------------------------------------------------------------
// Checksums
// ---------------------------------------------------------------------------

/// CRC-32 (IEEE 802.3, reflected polynomial `0xEDB88320`), as `zlib.crc32`
/// and the gzip trailer use it. `value` is the previously returned CRC so a
/// chained call continues the same stream (`crc32(a ++ b) == crc32(b,
/// crc32(a))`).
pub(crate) fn crc32(bytes: &[u8], value: u32) -> u32 {
    // `new_with_initial` takes the *finalized* CRC of the previous bytes,
    // which is exactly Node's `crc32(data, value)` argument.
    let mut hasher = crc32fast::Hasher::new_with_initial(value);
    hasher.update(bytes);
    hasher.finalize()
}

// ---------------------------------------------------------------------------
// Compression levels
// ---------------------------------------------------------------------------

/// Node's optional `options.level` mapped onto `flate2`'s level space.
///
/// `-1` is zlib's `Z_DEFAULT_COMPRESSION`, which is level 6; `None` means
/// "not supplied" and is the same thing.
fn compression_level(level: Option<i32>) -> u32 {
    match level {
        None | Some(-1) => Compression::default().level(),
        Some(level) if level < 0 => Compression::default().level(),
        Some(level) => level as u32,
    }
}

// ---------------------------------------------------------------------------
// DEFLATE core (RFC 1951) — delegated to flate2
// ---------------------------------------------------------------------------

/// Decode a raw DEFLATE stream (RFC 1951) — no zlib/gzip wrapper.
///
/// `max_output` bounds the decoded size. A DEFLATE stream is a
/// back-reference format, so a few hundred input bytes can legitimately
/// expand to gigabytes; without a ceiling an extension can exhaust host
/// memory with a payload it was handed rather than one it had to author.
pub(crate) fn inflate_raw(data: &[u8], max_output: usize) -> Result<Vec<u8>, ZlibError> {
    decode_limited(DeflateDecoder::new(data), max_output)
}

/// Encode a raw DEFLATE stream. `level` follows Node/zlib's convention:
/// `0` selects stored blocks, `1..=9` (and `None`, the default) select
/// compressed blocks.
pub(crate) fn deflate_raw(data: &[u8], level: Option<i32>) -> Vec<u8> {
    let mut encoder = DeflateEncoder::new(Vec::new(), Compression::new(compression_level(level)));
    encoder
        .write_all(data)
        .expect("writing to a Vec cannot fail");
    encoder.finish().expect("finishing into a Vec cannot fail")
}

/// Run a decoder through a `take` window one byte past `max_output`, then
/// refuse the result if the ceiling was reached.
///
/// The `take` is what makes the bound real: `read_to_end` never asks the
/// decoder for more than `max_output + 1` bytes, so a stream that declares a
/// 64 KiB stored block cannot make this allocate more than the ceiling
/// allows. The extra byte is how "exactly at the limit" is told apart from
/// "over it".
fn decode_limited<R: std::io::Read>(decoder: R, max_output: usize) -> Result<Vec<u8>, ZlibError> {
    let mut out = Vec::new();
    let mut limited = decoder.take(max_output as u64 + 1);
    limited.read_to_end(&mut out).map_err(map_io_error)?;
    if out.len() > max_output {
        return Err(ZlibError::data(format!(
            "decompressed size exceeds the {max_output} byte limit"
        )));
    }
    Ok(out)
}

/// Translate a `flate2` I/O failure into zlib's vocabulary.
///
/// `flate2` reports an incomplete stream as `UnexpectedEof` and everything
/// else — bad Huffman codes, a checksum mismatch, a corrupted header — as
/// `InvalidInput`. That split is exactly zlib's `Z_BUF_ERROR` (feed me more)
/// versus `Z_DATA_ERROR` (this will never decode).
fn map_io_error(error: std::io::Error) -> ZlibError {
    if error.kind() == std::io::ErrorKind::UnexpectedEof {
        ZlibError::buf("unexpected end of file")
    } else {
        ZlibError::data(error.to_string())
    }
}

// ---------------------------------------------------------------------------
// zlib wrapper (RFC 1950)
// ---------------------------------------------------------------------------

/// Wrap a raw DEFLATE stream in the zlib container (2-byte header +
/// Adler-32). `flate2` writes the header, including the `FLEVEL` byte that
/// reflects the requested level, so no part of the container is
/// hand-assembled.
pub(crate) fn zlib_compress(data: &[u8], level: Option<i32>) -> Vec<u8> {
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::new(compression_level(level)));
    encoder
        .write_all(data)
        .expect("writing to a Vec cannot fail");
    encoder.finish().expect("finishing into a Vec cannot fail")
}

/// Parse the zlib container, verifying the header and Adler-32 trailer.
///
/// `max_output` caps the decoded size; see [`inflate_raw`].
pub(crate) fn zlib_decompress(data: &[u8], max_output: usize) -> Result<Vec<u8>, ZlibError> {
    // The order below is zlib's, and it is the order an extension reading
    // `err.code` sees. Measured against Node v24.16.0 by handing
    // `inflateSync` inputs that fail one stage each:
    //
    //   len < 1            -> Z_BUF_ERROR "unexpected end of file"
    //   len < 2            -> Z_BUF_ERROR "unexpected end of file"
    //   header % 31 != 0   -> Z_DATA_ERROR "incorrect header check"
    //   cmf & 0x0F != 8    -> Z_DATA_ERROR "unknown compression method"
    //   len < 6            -> Z_BUF_ERROR "unexpected end of file"
    //
    // The checksum is checked *before* the method, which is the part that
    // is easy to get backwards: `00 00` has a valid checksum and is
    // "unknown compression method", while `de ad` has neither and is
    // "incorrect header check". And "not enough bytes yet" is always a
    // buffer problem, never a data problem — an extension that branches on
    // `Z_BUF_ERROR` to mean "feed me more" depends on that.
    if data.len() < 2 {
        return Err(ZlibError::buf("unexpected end of file"));
    }
    let cmf = data[0];
    let flg = data[1];
    if ((u16::from(cmf) << 8) | u16::from(flg)) % 31 != 0 {
        return Err(ZlibError::data("incorrect header check"));
    }
    if cmf & 0x0F != 8 {
        return Err(ZlibError::data("unknown compression method"));
    }
    if usize::from(cmf >> 4) > 7 {
        return Err(ZlibError::data("invalid window size"));
    }
    if flg & 0x20 != 0 {
        // Node's zlib answers Z_STREAM_ERROR here, not Z_DATA_ERROR, because
        // a preset dictionary is an unsupported *option*, not a broken
        // stream. `flate2` has no dictionary API to route this to.
        return Err(ZlibError::stream(
            "zlib preset dictionaries are not supported",
        ));
    }
    if data.len() < 6 {
        return Err(ZlibError::buf("unexpected end of file"));
    }
    // `ZlibDecoder` re-reads the header (which the checks above just
    // validated) and verifies the Adler-32 trailer itself.
    decode_limited(ZlibDecoder::new(data), max_output)
}

// ---------------------------------------------------------------------------
// gzip wrapper (RFC 1952)
// ---------------------------------------------------------------------------

/// Wrap a raw DEFLATE stream in the gzip container: a 10-byte header with
/// `FLG = 0`, `MTIME = 0` (reproducible output) and `OS = 255`.
pub(crate) fn gzip_compress(data: &[u8], level: Option<i32>) -> Vec<u8> {
    let mut encoder = GzBuilder::new()
        .mtime(0)
        .operating_system(0xFF)
        .write(Vec::new(), Compression::new(compression_level(level)));
    encoder
        .write_all(data)
        .expect("writing to a Vec cannot fail");
    encoder.finish().expect("finishing into a Vec cannot fail")
}

/// What a partial gzip-header parse can conclude.
pub(crate) enum GzipHeader {
    /// The bytes so far are a valid *prefix* of a header, but the header is
    /// not complete. `final_error` is what [`gzip_decompress`] reports when
    /// that prefix turns out to be all the input there will ever be.
    Incomplete(ZlibError),
    /// The header is this many bytes long; the DEFLATE body starts there.
    Complete(usize),
}

/// Parse as much of a gzip (RFC 1952) header as `data` holds.
///
/// This is the field walk [`gzip_decompress`] already does, in the same
/// order, but where the one-shot path must decide what a short buffer
/// *means*, a stream does not: "the rest of the header has not arrived yet"
/// is the normal state of a decoder that has been fed two bytes so far, so
/// it is reported as [`GzipHeader::Incomplete`] and the caller waits. Only a
/// wrong magic, method or reserved flag is an error, because no number of
/// further bytes can repair those.
pub(crate) fn gzip_header(data: &[u8]) -> Result<GzipHeader, ZlibError> {
    // The magic is read before the rest of the length is known, for the same
    // reason the zlib container reads it that way: zlib reports the *first*
    // thing wrong with what it can see.
    if data.len() < 2 {
        return Ok(GzipHeader::Incomplete(ZlibError::buf(
            "unexpected end of file",
        )));
    }
    if data[0] != 0x1F || data[1] != 0x8B {
        return Err(ZlibError::data("incorrect header check"));
    }
    if data.len() < 3 {
        return Ok(GzipHeader::Incomplete(ZlibError::buf(
            "unexpected end of file",
        )));
    }
    if data[2] != 8 {
        return Err(ZlibError::data("unknown compression method"));
    }
    if data.len() < 10 {
        return Ok(GzipHeader::Incomplete(ZlibError::buf(
            "unexpected end of file",
        )));
    }
    let flags = data[3];
    if flags & 0xE0 != 0 {
        return Err(ZlibError::data("reserved gzip header flags are set"));
    }
    let mut cursor = 10usize;
    if flags & 0x04 != 0 {
        // FEXTRA: 2-byte little-endian length followed by that many bytes.
        if data.len() < cursor + 2 {
            return Ok(GzipHeader::Incomplete(ZlibError::data(
                "gzip extra field is truncated",
            )));
        }
        let length = usize::from(data[cursor]) | (usize::from(data[cursor + 1]) << 8);
        cursor += 2 + length;
        if data.len() < cursor {
            return Ok(GzipHeader::Incomplete(ZlibError::data(
                "gzip extra field is truncated",
            )));
        }
    }
    for mask in [0x08u8, 0x10] {
        // FNAME / FCOMMENT: NUL-terminated.
        if flags & mask != 0 {
            let Some(end) = data[cursor..].iter().position(|byte| *byte == 0) else {
                return Ok(GzipHeader::Incomplete(ZlibError::data(
                    "gzip header string is not terminated",
                )));
            };
            cursor += end + 1;
        }
    }
    if flags & 0x02 != 0 {
        // FHCRC: 2-byte header CRC, checked only for presence.
        cursor += 2;
        if data.len() < cursor {
            return Ok(GzipHeader::Incomplete(ZlibError::data(
                "gzip header CRC is truncated",
            )));
        }
    }
    Ok(GzipHeader::Complete(cursor))
}

/// Parse the gzip container (header + deflate + CRC-32/ISIZE trailer).
///
/// `max_output` caps the decoded size; see [`inflate_raw`].
pub(crate) fn gzip_decompress(data: &[u8], max_output: usize) -> Result<Vec<u8>, ZlibError> {
    // Same staging as the zlib container, and the same reason the magic is
    // read before the rest of the length is known: `gunzipSync` of
    // `"hello"` is Z_DATA_ERROR on Node even though five bytes is fewer
    // than a gzip header, because zlib reads what it can and reports the
    // *first* thing wrong with it. Only a stream that starts correctly
    // and then runs out is Z_BUF_ERROR.
    let cursor = match gzip_header(data)? {
        GzipHeader::Complete(len) => len,
        GzipHeader::Incomplete(error) => return Err(error),
    };
    if data.len() < cursor + 8 {
        return Err(ZlibError::buf("unexpected end of file"));
    }
    let decoded = inflate_raw(&data[cursor..data.len() - 8], max_output)?;
    let trailer = &data[data.len() - 8..];
    let expected_crc = u32::from_le_bytes([trailer[0], trailer[1], trailer[2], trailer[3]]);
    let expected_size = u32::from_le_bytes([trailer[4], trailer[5], trailer[6], trailer[7]]);
    if crc32(&decoded, 0) != expected_crc {
        return Err(ZlibError::data("incorrect gzip data check (CRC-32)"));
    }
    if decoded.len() as u32 != expected_size {
        return Err(ZlibError::data("incorrect gzip length check (ISIZE)"));
    }
    Ok(decoded)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A limit the round-trip tests never reach.
    const TEST_LIMIT: usize = 8 * 1024 * 1024;

    fn round_trip(payload: &[u8], level: Option<i32>) {
        let compressed = deflate_raw(payload, level);
        let decoded = inflate_raw(&compressed, TEST_LIMIT).expect("inflate our own output");
        assert_eq!(decoded, payload, "level {level:?}");
    }

    #[test]
    fn raw_deflate_round_trips_every_level() {
        let payload = b"the quick brown fox jumps over the lazy dog, the quick brown fox";
        for level in [None, Some(0), Some(1), Some(6), Some(9)] {
            round_trip(payload, level);
        }
    }

    #[test]
    fn raw_deflate_round_trips_edge_payloads() {
        round_trip(b"", Some(6));
        round_trip(&[0u8], Some(6));
        round_trip(b"a", Some(0));
        round_trip(&[0u8; 70_000], Some(6));
        let all_bytes: Vec<u8> = (0..=255u16).map(|byte| byte as u8).collect();
        round_trip(&all_bytes, Some(6));
        // Long-distance match: two copies of a long block separated by noise.
        let mut spaced = b"abcdefgh".repeat(64);
        spaced.extend(std::iter::repeat_n(0xAB, 40));
        spaced.extend(b"abcdefgh".repeat(64));
        round_trip(&spaced, Some(6));
    }

    #[test]
    fn zlib_and_gzip_wrappers_round_trip() {
        let payload = "pi-rust zlib interop — 世界 1234567890".as_bytes();
        let zlibbed = zlib_compress(payload, None);
        assert_eq!(zlibbed[0], 0x78);
        assert_eq!(
            zlib_decompress(&zlibbed, TEST_LIMIT).expect("zlib decode"),
            payload
        );

        let gzipped = gzip_compress(payload, None);
        assert_eq!(&gzipped[..3], &[0x1F, 0x8B, 8]);
        assert_eq!(
            gzip_decompress(&gzipped, TEST_LIMIT).expect("gzip decode"),
            payload
        );
    }

    /// The zlib `FLEVEL` byte is a function of the level, and zlib (so any
    /// decoder that sniffs it) reads it. `flate2` writes the same values
    /// Node's zlib does: `0x01` for levels 0-1, `0x9C` for the default,
    /// `0xDA` for level 9.
    #[test]
    fn zlib_header_reflects_the_level() {
        let payload = b"level markers";
        for (level, expected_flevel) in [
            (Some(0), 0x01u8),
            (Some(1), 0x01),
            (Some(6), 0x9C),
            (Some(9), 0xDA),
        ] {
            let encoded = zlib_compress(payload, level);
            assert_eq!(encoded[0], 0x78);
            assert_eq!(encoded[1], expected_flevel, "level {level:?} FLEVEL");
        }
    }

    #[test]
    fn gzip_header_is_reproducible() {
        // MTIME 0 and OS unknown, so the same input always compresses to the
        // same bytes; XFL is 0 at the default level.
        let encoded = gzip_compress(b"reproducible", None);
        assert_eq!(
            &encoded[..10],
            &[0x1F, 0x8B, 8, 0, 0, 0, 0, 0, 0, 0xFF],
            "gzip header"
        );
    }

    /// Level 0 must emit a stored block (`BTYPE=00`), which is what Node's
    /// `level: 0` means and what `deflateSync` callers use to get a
    /// container without paying for compression.
    #[test]
    fn level_zero_uses_stored_blocks() {
        let encoded = deflate_raw(b"stored please", Some(0));
        // First byte: BFINAL=1, BTYPE=00, then five bits of padding.
        assert_eq!(encoded[0] & 0x06, 0, "expected a stored block");
        assert_eq!(
            inflate_raw(&encoded, TEST_LIMIT).expect("decode"),
            b"stored please"
        );
    }

    #[test]
    fn corrupt_streams_are_rejected_with_node_codes() {
        let payload = b"checksum me";
        let mut zlibbed = zlib_compress(payload, None);
        // Flip a bit in the middle of the deflate body (not the trailer).
        zlibbed[3] ^= 0x01;
        assert!(zlib_decompress(&zlibbed, TEST_LIMIT).is_err());

        let mut gzipped = gzip_compress(payload, None);
        let crc_at = gzipped.len() - 8;
        gzipped[crc_at] ^= 0xFF;
        let error = gzip_decompress(&gzipped, TEST_LIMIT).expect_err("crc mismatch");
        assert_eq!(error.code, "Z_DATA_ERROR");

        assert_eq!(
            gzip_decompress(b"not gzip at all, but long enough", TEST_LIMIT)
                .expect_err("bad magic")
                .code,
            "Z_DATA_ERROR"
        );
        assert!(zlib_decompress(&zlibbed[..2], TEST_LIMIT).is_err());
    }

    /// A truncated stream is a buffer problem, not a data problem: this is
    /// the `err.code` an extension uses to decide "read more and retry".
    #[test]
    fn truncated_streams_report_buffer_errors() {
        let full = zlib_compress(b"truncate me in the middle of the body", None);
        let truncated = &full[..full.len() / 2];
        let error = zlib_decompress(truncated, TEST_LIMIT).expect_err("truncated");
        assert_eq!(error.code, "Z_BUF_ERROR", "{error:?}");
    }

    /// A corrupt Adler-32 trailer must be caught, and by the decoder rather
    /// than by a local checksum function.
    #[test]
    fn bad_zlib_trailer_is_a_data_error() {
        let mut zlibbed = zlib_compress(b"adler me", None);
        let last = zlibbed.len() - 1;
        zlibbed[last] ^= 0xFF;
        let error = zlib_decompress(&zlibbed, TEST_LIMIT).expect_err("bad adler");
        assert_eq!(error.code, "Z_DATA_ERROR", "{error:?}");
    }

    /// A ~4 MB payload of one repeated byte deflates to a few hundred bytes,
    /// which is exactly the shape a decompression bomb takes. Without a
    /// ceiling the caller would materialize the whole thing before the
    /// checksum ever got a chance to reject it.
    #[test]
    fn decompressed_size_is_capped() {
        let payload = vec![0x5Au8; 4 * 1024 * 1024];
        let zlibbed = zlib_compress(&payload, None);
        let gzipped = gzip_compress(&payload, None);
        let raw = deflate_raw(&payload, Some(9));
        assert!(
            zlibbed.len() * 100 < payload.len(),
            "fixture should compress well past 100:1 to be a bomb"
        );

        let limit = 64 * 1024;
        for (name, error) in [
            (
                "zlib",
                zlib_decompress(&zlibbed, limit).expect_err("capped"),
            ),
            (
                "gzip",
                gzip_decompress(&gzipped, limit).expect_err("capped"),
            ),
            ("raw", inflate_raw(&raw, limit).expect_err("capped")),
        ] {
            assert_eq!(error.code, "Z_DATA_ERROR", "{name}");
            assert!(error.message.contains("limit"), "{name}: {error:?}");
        }

        // Under the ceiling the same streams still decode, so the cap
        // rejects on size rather than on the input.
        assert_eq!(
            zlib_decompress(&zlibbed, payload.len()).unwrap().len(),
            payload.len()
        );
        assert_eq!(
            gzip_decompress(&gzipped, payload.len()).unwrap().len(),
            payload.len()
        );
        assert_eq!(
            inflate_raw(&raw, payload.len()).unwrap().len(),
            payload.len()
        );
    }

    /// A stored block declares its length up front, so the limit has to be
    /// checked before the bytes are read — otherwise a 64 KiB stored block
    /// still gets copied into a buffer sized by the attacker.
    #[test]
    fn stored_blocks_are_rejected_before_they_are_copied() {
        let mut stream = vec![0x01u8]; // final, block type 0 (stored)
        stream.extend_from_slice(&(64_000u16).to_le_bytes());
        stream.extend_from_slice(&(!(64_000u16)).to_le_bytes());
        stream.extend(std::iter::repeat_n(0u8, 64_000));
        let error = inflate_raw(&stream, 1024).expect_err("capped");
        assert!(error.message.contains("limit"), "{error:?}");
    }

    #[test]
    fn crc32_matches_the_spec_vectors() {
        assert_eq!(crc32(b"", 0), 0);
        assert_eq!(crc32(b"123456789", 0), 3_421_780_262);
        assert_eq!(crc32(b"456789", crc32(b"123", 0)), 3_421_780_262);
    }

    /// Node's `zlib.crc32(data, value)` continues a previous checksum; the
    /// gzip trailer relies on the same `new_with_initial` semantics.
    #[test]
    fn crc32_chains_like_node() {
        let a = crc32(b"the quick ", 0);
        let chained = crc32(b"brown fox", a);
        assert_eq!(chained, crc32(b"the quick brown fox", 0));
    }
}
