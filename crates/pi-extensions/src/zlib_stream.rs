//! `node:zlib`'s streaming half, on top of the same [`flate2`] the one-shot
//! [`crate::deflate`] ops use.
//!
//! # Why this file exists
//!
//! `zlib.gunzipSync` and friends are **one-shot**: bytes in, bytes out, and
//! nothing survives the call. Node's `createGunzip()` and its eleven
//! siblings are **streams**: bytes in over an arbitrary number of `write`
//! calls, bytes out over an arbitrary number of `data` events, and the
//! codec's internal state (a 32 KiB window, a half-consumed block header,
//! an unverified Adler-32) has to survive between them. A chunk boundary
//! can land in the middle of a deflate block, so the decoder cannot be
//! "called per chunk" — it has to be *one decoder* fed repeatedly.
//!
//! That is why this is a stateful registry with a handle, exactly the shape
//! `net`'s [`crate::net_tcp`] uses for its connections: Rust owns the
//! resource and the state, JavaScript owns the `stream.Transform` class body
//! that turns `write` / `end` / `destroy` into calls here, and nothing in
//! this file knows that a `Transform` exists.
//!
//! # The codec choice is the library's
//!
//! `flate2` supplies both halves. The encoders are `write::{GzEncoder,
//! ZlibEncoder, DeflateEncoder}` — a `Write` is always ready, so feeding one
//! across chunk boundaries needs nothing from this file. The decoders are the
//! low-level `flate2::Decompress`, which is the only incremental inflate
//! `flate2` offers.
//!
//! The `read::{GzDecoder, ZlibDecoder, DeflateDecoder}` decoders look like the
//! obvious choice and are *not*: they treat a source that returns `Ok(0)` as a
//! permanent end of input, because they are built for finite sources (a file,
//! one `Buffer`). Fed the same gzip bytes in two halves they fail with
//! `unexpected end of file` and emit nothing, which is precisely the case a
//! `Transform` is. `Decompress` is the same `miniz_oxide` backend with the
//! "am I done?" question left to the caller, so [`Decoder::pump`] drives it
//! and treats `Status::BufError` as *wait for more bytes* rather than as
//! failure.
//!
//! The one thing `Decompress` cannot do is read a gzip container: its
//! `new_gzip` constructor is behind `flate2`'s `any_zlib` feature (a C zlib),
//! which this build does not use. So the header is parsed by
//! [`crate::deflate::gzip_header`] — the same walk `gunzipSync` already does,
//! in the same order — and the body is inflated bare. What is left below is
//! the staging that the header/trailer framing implies, not a codec.

use std::collections::HashMap;
use std::io::{self, Write};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

use flate2::write::{DeflateEncoder, GzEncoder, ZlibEncoder};
use flate2::{Compression, Decompress, FlushDecompress, Status};

use crate::deflate::{crc32, gzip_header, GzipHeader, ZlibError, MAX_DECOMPRESSED_SIZE};

/// Map an `io::Error` onto the zlib code an extension branches on.
///
/// The two that matter are separated by *when* they can happen, and Node
/// separates them the same way: a stream that is merely incomplete is
/// `Z_BUF_ERROR "unexpected end of file"` and only surfaces at `_flush`,
/// while a stream that is actually wrong is `Z_DATA_ERROR` and surfaces the
/// moment the bad byte is read. `UnexpectedEof` is the former; everything
/// else out of `flate2` is the latter.
fn map_io(error: &io::Error) -> ZlibError {
    if error.kind() == io::ErrorKind::UnexpectedEof {
        ZlibError::buf("unexpected end of file")
    } else {
        ZlibError::data(error.to_string())
    }
}

/// The compression level, following `crate::deflate`'s convention.
fn level(level: Option<i32>) -> Compression {
    match level {
        None | Some(-1) => Compression::default(),
        Some(value) if value < 0 => Compression::default(),
        Some(value) => Compression::new(value as u32),
    }
}

// ---------------------------------------------------------------------------
// Encoders
// ---------------------------------------------------------------------------

/// A streaming encoder. `Option` because `finish` consumes the underlying
/// `flate2` encoder, and a `Transform` may be flushed exactly once.
enum Encoder {
    Gzip(Option<GzEncoder<Vec<u8>>>),
    Zlib(Option<ZlibEncoder<Vec<u8>>>),
    Raw(Option<DeflateEncoder<Vec<u8>>>),
}

impl Encoder {
    fn new(format: Format, level_value: Option<i32>) -> Self {
        let compression = level(level_value);
        match format {
            Format::Gzip => Self::Gzip(Some(GzEncoder::new(Vec::new(), compression))),
            Format::Zlib => Self::Zlib(Some(ZlibEncoder::new(Vec::new(), compression))),
            Format::Raw => Self::Raw(Some(DeflateEncoder::new(Vec::new(), compression))),
            // `Auto` is a decoder-only format, so a stream that resolved to
            // it is decoding and there is nothing to encode. The `resolve`
            // table is what guarantees that: `unzip` is the only name that
            // maps here and it maps to `Direction::Decompress`.
            Format::Auto => Self::Raw(Some(DeflateEncoder::new(Vec::new(), compression))),
        }
    }

    /// Feed a chunk and return whatever output it made available.
    fn write(&mut self, chunk: &[u8]) -> Result<Vec<u8>, ZlibError> {
        macro_rules! drive {
            ($slot:expr) => {{
                let encoder = $slot
                    .as_mut()
                    .ok_or_else(|| ZlibError::stream("the stream has already been finished"))?;
                encoder.write_all(chunk).map_err(|e| map_io(&e))?;
                // A sync flush, so each `write` produces output a Transform
                // can push. Without it a small payload would sit in the
                // encoder's window until `_flush`, and `createGunzip`'s
                // counterpart would emit nothing until `end()`.
                encoder.flush().map_err(|e| map_io(&e))?;
                Ok(std::mem::take(encoder.get_mut()))
            }};
        }
        match self {
            Self::Gzip(slot) => drive!(slot),
            Self::Zlib(slot) => drive!(slot),
            Self::Raw(slot) => drive!(slot),
        }
    }

    /// Emit the trailer and hand back the last of the output.
    fn finish(&mut self) -> Result<Vec<u8>, ZlibError> {
        macro_rules! finish {
            ($slot:expr) => {{
                let encoder = $slot
                    .take()
                    .ok_or_else(|| ZlibError::stream("the stream has already been finished"))?;
                encoder.finish().map_err(|e| map_io(&e))
            }};
        }
        match self {
            Self::Gzip(slot) => finish!(slot),
            Self::Zlib(slot) => finish!(slot),
            Self::Raw(slot) => finish!(slot),
        }
    }
}

// ---------------------------------------------------------------------------
// Decoders
// ---------------------------------------------------------------------------

/// Bytes of spare room [`Decoder::pump`] asks for per `Decompress` call.
/// Large enough that a typical chunk settles in one or two calls, small
/// enough that a `write` of a few bytes does not allocate a large buffer.
const OUT_CHUNK: usize = 32 * 1024;

/// The length of a gzip member's trailer: a CRC-32 and an ISIZE. These are
/// what is left staged once the codec has reported `Status::StreamEnd`.
const GZIP_TRAILER_LEN: usize = 8;

/// A streaming decoder: one `flate2::Decompress` plus whatever the container
/// around the DEFLATE body needs.
///
/// The zlib container needs nothing beyond the codec — `Decompress::new(true)`
/// reads the two-byte header and verifies the Adler-32 itself. The gzip
/// container needs the header parsed off and the trailer checked, because
/// the `miniz_oxide` backend has no gzip-aware inflate (see the module docs).
struct Decoder {
    format: Format,
    /// The codec. `Decompress::new(true)` for the zlib container, bare
    /// DEFLATE for raw *and* for a gzip body whose header has been parsed.
    inner: Decompress,
    /// Bytes received but not yet handed to `inner`.
    staged: Vec<u8>,
    /// gzip only: set once the staged prefix is known to be a whole header.
    /// While it is `None` the staged bytes are still a header candidate.
    header_done: bool,
    /// Whether the DEFLATE stream reached its final block, i.e. whether the
    /// input seen so far is a complete stream. This is what separates "a
    /// truncated stream" (`Z_BUF_ERROR` at `end()`) from "a complete one".
    complete: bool,
    /// gzip only: CRC-32 and length of everything decoded so far, so the
    /// trailer can be checked at `end()` without retaining the output.
    crc: u32,
    decoded: u64,
}

impl Decoder {
    fn new(format: Format) -> Self {
        Self {
            format,
            // `Auto` starts as bare DEFLATE and is replaced below: whichever
            // container the first two bytes name, its body is inflated the
            // same way, and only the *container* differs — the gzip header
            // is parsed off by hand because `miniz_oxide` has no gzip mode,
            // and the zlib header is left to the codec.
            inner: Decompress::new(format == Format::Zlib),
            staged: Vec::new(),
            header_done: false,
            complete: false,
            crc: 0,
            decoded: 0,
        }
    }

    /// Feed compressed input and return the decompressed bytes it yielded.
    fn write(&mut self, chunk: &[u8], ceiling: usize) -> Result<Vec<u8>, ZlibError> {
        self.staged.extend_from_slice(chunk);
        self.drain(ceiling)
    }

    /// Hand the staged input to the codec and return what came out.
    ///
    /// Everything staged is offered, *including* what turns out to be the
    /// gzip trailer: `Decompress` stops at the end of the final DEFLATE
    /// block and reports `Status::StreamEnd` without consuming the bytes
    /// after it, so the trailer is simply what is left over. Holding eight
    /// bytes back to guess at the boundary — which is what a decoder that
    /// cannot ask the codec where the stream ended would have to do —
    /// instead delays the last of the decoded output until the next write,
    /// and loses it entirely if the trailer turns out to be wrong.
    fn drain(&mut self, ceiling: usize) -> Result<Vec<u8>, ZlibError> {
        if self.complete {
            // The stream already ended. What is staged is its trailer, and
            // re-offering it would be read as the start of a second stream.
            return Ok(Vec::new());
        }
        if !self.header_done {
            match self.format {
                Format::Auto => {
                    // Two bytes are the whole of the check, and they are the
                    // same two bytes `gzip_header` insists on before it will
                    // say anything, so this cannot disagree with the gzip
                    // path below.
                    if self.staged.len() < 2 {
                        return Ok(Vec::new());
                    }
                    self.format = if self.staged[..2] == [0x1F, 0x8B] {
                        Format::Gzip
                    } else {
                        Format::Zlib
                    };
                    match self.format {
                        // The codec was built without a zlib header because
                        // the container was not known when it was built, and
                        // now it is. `reset` is free here because no input
                        // has been fed yet — which is the only point at which
                        // the container is decided.
                        Format::Zlib => self.inner.reset(true),
                        // gzip still has its header to parse off, so this
                        // write goes no further.
                        _ => return self.drain(ceiling),
                    }
                }
                Format::Gzip => match gzip_header(&self.staged)? {
                    GzipHeader::Complete(len) => {
                        self.staged.drain(..len);
                        self.header_done = true;
                    }
                    // A header that is merely short is the normal state of a
                    // stream that has been fed two bytes so far, not a
                    // failure.
                    GzipHeader::Incomplete(_) => return Ok(Vec::new()),
                },
                Format::Zlib | Format::Raw => self.header_done = true,
            }
        }
        if self.staged.is_empty() {
            return Ok(Vec::new());
        }
        let mut out = Vec::new();
        // The staged bytes are moved aside so the codec can read them while
        // `self` is borrowed mutably; whatever the codec did not take goes
        // back, whether it succeeded or not.
        let mut staged = std::mem::take(&mut self.staged);
        let outcome = self.pump(&staged, FlushDecompress::None, &mut out, ceiling);
        staged.drain(..outcome.as_ref().map_or(0, |taken| *taken));
        self.staged = staged;
        self.account(&out);
        outcome.map(|_| out)
    }

    /// Drive [`Decompress`] over `input` until it stops making progress, and
    /// return how many input bytes it took.
    ///
    /// `Decompress::decompress_vec` reports neither consumption nor output
    /// length, but `total_in` is cumulative, so the difference across a call
    /// is exactly the input the codec used. The loop runs at least once —
    /// `finish` calls it with no input at all — and then continues only while
    /// the codec is taking bytes and there are bytes left, which is what
    /// "needs more input" looks like from the outside.
    ///
    /// `flush` is [`FlushDecompress::None`] for a `write` and
    /// [`FlushDecompress::Finish`] for `finish`, and the difference is not
    /// cosmetic: a stream fed a byte at a time consumes every byte it is
    /// given and reports `Status::Ok` throughout, because "no more input
    /// *right now*" and "the stream is over" look identical to a codec that
    /// is not being told which of the two it is. Only the `Finish` call
    /// settles it, which is why an input that stopped short is detectable at
    /// `finish` and not before.
    fn pump(
        &mut self,
        input: &[u8],
        flush: FlushDecompress,
        out: &mut Vec<u8>,
        ceiling: usize,
    ) -> Result<usize, ZlibError> {
        let mut consumed = 0usize;
        loop {
            // `decompress_vec` writes into the vector's *spare capacity* and
            // never grows it, so the room has to exist before the call.
            out.reserve(OUT_CHUNK);
            let before = self.inner.total_in();
            let status = self
                .inner
                .decompress_vec(&input[consumed..], out, flush)
                .map_err(|error| ZlibError::data(error.to_string()))?;
            let used = usize::try_from(self.inner.total_in() - before).unwrap_or(usize::MAX);
            consumed += used;
            // The ceiling is on the whole stream, not on one `write`, so the
            // bytes decoded by earlier calls count too.
            if self.decoded + out.len() as u64 > ceiling as u64 {
                return Err(ZlibError::data(format!(
                    "decompressed size exceeds the {ceiling} byte limit"
                )));
            }
            match status {
                Status::StreamEnd => {
                    self.complete = true;
                    return Ok(consumed);
                }
                // `BufError` is zlib's "no progress possible right now", not
                // its error code, so it is not a failure here.
                Status::Ok | Status::BufError => {
                    if used == 0 || consumed >= input.len() {
                        return Ok(consumed);
                    }
                }
            }
        }
    }

    /// Fold a chunk of output into the running gzip trailer check.
    fn account(&mut self, out: &[u8]) {
        self.decoded += out.len() as u64;
        if self.format == Format::Gzip {
            self.crc = crc32(out, self.crc);
        }
    }

    /// End the stream: emit whatever is still staged, then check that the
    /// stream was actually complete and that its trailer agrees.
    ///
    /// This is where "the input ended before the stream finished" becomes the
    /// `Z_BUF_ERROR` a caller expects at `end()` — it cannot be detected
    /// earlier, because mid-stream there is no way to tell a pause from a
    /// truncation.
    fn finish(&mut self, ceiling: usize) -> Result<Vec<u8>, ZlibError> {
        let mut out = self.drain(ceiling)?;
        if !self.complete {
            // No input is left, so this call exists only to tell the codec
            // that there will not be any more. It is the one that turns
            // "consumed everything you gave me" into `Status::StreamEnd` or
            // into the "still not finished" the caller sees below — and it
            // is why a truncated stream cannot be detected any earlier.
            self.pump(&[], FlushDecompress::Finish, &mut out, ceiling)?;
        }
        self.account(&out);
        // Checked before the trailer: a body that stopped short has no
        // trailer to complain about — the complaint is that the stream never
        // finished. This also covers a stream that ended inside its header,
        // since the codec is never reached in that case.
        //
        if !self.complete {
            return Err(ZlibError::buf("unexpected end of file"));
        }
        if self.format != Format::Gzip {
            return Ok(out);
        }
        if self.staged.len() < GZIP_TRAILER_LEN {
            return Err(ZlibError::buf("unexpected end of file"));
        }
        if let Some(reason) = self.trailer_mismatch() {
            return Err(ZlibError::data(reason));
        }
        Ok(out)
    }

    /// Why the staged gzip trailer disagrees with what was decoded, if it
    /// does. `None` means there is no trailer to disagree with — which is
    /// itself the answer for a short input, and the reason that case reads
    /// as `Z_BUF_ERROR` rather than a checksum failure.
    fn trailer_mismatch(&self) -> Option<&'static str> {
        if self.format != Format::Gzip || self.staged.len() < GZIP_TRAILER_LEN {
            return None;
        }
        let trailer: [u8; GZIP_TRAILER_LEN] = self.staged[..GZIP_TRAILER_LEN]
            .try_into()
            .expect("the slice is exactly GZIP_TRAILER_LEN bytes");
        if self.crc != u32::from_le_bytes(trailer[..4].try_into().expect("four bytes")) {
            return Some("incorrect gzip data check (CRC-32)");
        }
        if self.decoded as u32 != u32::from_le_bytes(trailer[4..].try_into().expect("four bytes")) {
            return Some("incorrect gzip length check (ISIZE)");
        }
        None
    }
}

// ---------------------------------------------------------------------------
// Format + the unified stream
// ---------------------------------------------------------------------------

/// The container / direction a stream speaks. `createGunzip` and
/// `createGzip` are the same name with the direction flipped, so one enum
/// covers both and the JS side never has to know which half it holds.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Format {
    /// gzip container (RFC 1952) — `gzip` / `gunzip` / `createGzip` /
    /// `createGunzip`.
    Gzip,
    /// zlib container (RFC 1950) — `deflate` / `inflate` / `createDeflate` /
    /// `createInflate`.
    Zlib,
    /// bare DEFLATE (RFC 1951) — `deflateRaw` / `inflateRaw` /
    /// `createDeflateRaw` / `createInflateRaw`.
    Raw,
    /// gzip or zlib, decided from the first two bytes — `unzip` /
    /// `createUnzip`.
    ///
    /// This is not an alias for [`Format::Zlib`], and measuring Node is what
    /// shows it: `createUnzip()` reading a zlib stream succeeds where
    /// `createInflate()` would too, but it *also* reads a gzip stream, which
    /// `createInflate()` rejects with `Z_DATA_ERROR "incorrect header
    /// check"`. Bare DEFLATE it refuses, because the two-byte check is all
    /// it does.
    Auto,
}

/// The direction a stream runs in. `createGzip` and `createGunzip` are the
/// same container, so direction is a separate axis from the format.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Direction {
    Compress,
    Decompress,
}

/// Resolve the constructor name the JavaScript side passes into the container
/// it speaks *and* the direction it runs in.
///
/// Both facts come from one name, so they are read from one table. Deciding
/// the direction by inspecting the name separately is how `createGunzip`
/// ends up compressing, because `"createGunzip".starts_with("gunzip")` is
/// false. The names are Node's own: the `create*` forms are the streaming
/// `Transform`s, the bare forms are the historical aliases.
fn resolve(name: &str) -> Option<(Format, Direction)> {
    const GZIP: Format = Format::Gzip;
    const ZLIB: Format = Format::Zlib;
    const RAW: Format = Format::Raw;
    const AUTO: Format = Format::Auto;
    const OUT: Direction = Direction::Compress;
    const IN: Direction = Direction::Decompress;
    Some(match name {
        "gzip" | "createGzip" => (GZIP, OUT),
        "gunzip" | "createGunzip" => (GZIP, IN),
        "deflate" | "createDeflate" => (ZLIB, OUT),
        "unzip" | "createUnzip" => (AUTO, IN),
        "inflate" | "createInflate" => (ZLIB, IN),
        "deflateRaw" | "createDeflateRaw" => (RAW, OUT),
        "inflateRaw" | "createInflateRaw" => (RAW, IN),
        _ => return None,
    })
}

/// The options Node's `create*` constructors accept that this host acts on.
///
/// A struct rather than positional arguments because the set grows: a
/// `zlib.createGunzip({ level, maxOutputLength, chunkSize })` call is one
/// object on the JS side, and it should be one value here.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Options {
    /// `options.level` — the compression level. `None` is zlib's default
    /// (6), which is also what `-1` means.
    pub level: Option<i32>,
    /// `options.maxOutputLength` — a ceiling on the decoded size.
    ///
    /// A stream is fed bytes it did not author, and DEFLATE's ratio is
    /// bounded only by its 32 KiB window, so a few hundred input bytes can
    /// legally expand past a gigabyte. `None` falls back to
    /// [`MAX_DECOMPRESSED_SIZE`], which is the same default the one-shot
    /// ops use.
    pub max_output: Option<usize>,
}

impl Options {
    /// The ceiling this stream decodes under.
    fn ceiling(&self) -> usize {
        self.max_output.unwrap_or(MAX_DECOMPRESSED_SIZE)
    }
}

/// One live zlib stream: a codec plus the direction it runs in.
pub(crate) struct Stream {
    inner: Inner,
    ceiling: usize,
}

enum Inner {
    Compress(Encoder),
    Decompress(Decoder),
}

impl Stream {
    pub(crate) fn new(name: &str, options: Options) -> Result<Self, ZlibError> {
        let (format, direction) = resolve(name)
            .ok_or_else(|| ZlibError::stream(format!("unknown zlib stream `{name}`")))?;
        let inner = match direction {
            Direction::Compress => Inner::Compress(Encoder::new(format, options.level)),
            Direction::Decompress => Inner::Decompress(Decoder::new(format)),
        };
        Ok(Self {
            inner,
            ceiling: options.ceiling(),
        })
    }

    /// Feed a chunk; returns the output available right now.
    pub(crate) fn write(&mut self, chunk: &[u8]) -> Result<Vec<u8>, ZlibError> {
        match &mut self.inner {
            Inner::Compress(encoder) => encoder.write(chunk),
            Inner::Decompress(decoder) => decoder.write(chunk, self.ceiling),
        }
    }

    /// End the stream; returns the last of the output (an encoder's
    /// trailer, a decoder's tail). A second call is a `Z_STREAM_ERROR`,
    /// which is what a `Transform` whose `_flush` somehow ran twice gets.
    pub(crate) fn finish(&mut self) -> Result<Vec<u8>, ZlibError> {
        match &mut self.inner {
            Inner::Compress(encoder) => encoder.finish(),
            // A decoder has no trailer of its own, but it may still be
            // holding output the last `write` did not emit, and — more
            // importantly — an *incomplete* stream is only detectable now.
            // `Decoder::finish` surfaces that as the `Z_BUF_ERROR` a caller
            // expects at `end()`.
            Inner::Decompress(decoder) => decoder.finish(self.ceiling),
        }
    }
}

// ---------------------------------------------------------------------------
// Registry
// ---------------------------------------------------------------------------

/// Live streams, keyed by an opaque handle. The shape is `net`'s
/// [`crate::net_tcp::TcpRegistry`] verbatim: a `Mutex<HashMap>` plus a
/// monotonic counter, with handle `0` reserved so a `Socket`-style "no
/// stream" sentinel stays unambiguous.
#[derive(Clone, Default)]
pub(crate) struct StreamRegistry {
    inner: std::sync::Arc<RegistryInner>,
}

#[derive(Default)]
struct RegistryInner {
    streams: Mutex<HashMap<u64, Stream>>,
    next: AtomicU64,
}

impl StreamRegistry {
    /// A registry with no streams in it. Named rather than left to
    /// `Default` so the host's field list reads as a list of registries.
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Create a stream and return its handle.
    pub(crate) fn open(&self, name: &str, options: Options) -> Result<u64, ZlibError> {
        let stream = Stream::new(name, options)?;
        let mut streams = self
            .inner
            .streams
            .lock()
            .map_err(|_| ZlibError::stream("the zlib stream registry is poisoned"))?;
        // From 1: handle `0` is the "no such stream" sentinel, and a stream
        // is a thing an extension holds rather than a thing that failed, so
        // the sentinel has to stay unambiguous.
        let handle = self.inner.next.fetch_add(1, Ordering::Relaxed).max(1);
        streams.insert(handle, stream);
        Ok(handle)
    }

    fn with<T>(
        &self,
        handle: u64,
        action: impl FnOnce(&mut Stream) -> Result<T, ZlibError>,
    ) -> Result<T, ZlibError> {
        let mut streams = self
            .inner
            .streams
            .lock()
            .map_err(|_| ZlibError::stream("the zlib stream registry is poisoned"))?;
        let stream = streams
            .get_mut(&handle)
            .ok_or_else(|| ZlibError::stream("no such zlib stream"))?;
        action(stream)
    }

    /// Feed a chunk into a live stream.
    pub(crate) fn write(&self, handle: u64, chunk: &[u8]) -> Result<Vec<u8>, ZlibError> {
        self.with(handle, |stream| stream.write(chunk))
    }

    /// End a live stream and remove it.
    pub(crate) fn finish(&self, handle: u64) -> Result<Vec<u8>, ZlibError> {
        let mut streams = self
            .inner
            .streams
            .lock()
            .map_err(|_| ZlibError::stream("the zlib stream registry is poisoned"))?;
        let stream = streams
            .get_mut(&handle)
            .ok_or_else(|| ZlibError::stream("no such zlib stream"))?;
        let tail = stream.finish();
        streams.remove(&handle);
        tail
    }

    /// Drop a live stream without finishing it (a `destroy()` mid-stream).
    pub(crate) fn close(&self, handle: u64) {
        if let Ok(mut streams) = self.inner.streams.lock() {
            streams.remove(&handle);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The contract that makes a streaming codec worth having: feeding the
    /// same bytes one chunk at a time has to produce the same *decoded*
    /// output as feeding them all at once. This is the property Node's
    /// `createGunzip` relies on and the one a per-chunk "decompress each
    /// chunk independently" implementation cannot have.
    fn round_trip_chunks(name: &str, payload: &[u8], chunk_size: usize) -> Vec<u8> {
        let compressor_name = match name {
            "createGunzip" => "createGzip",
            "createInflate" => "createDeflate",
            "createInflateRaw" => "createDeflateRaw",
            other => panic!("no compressor paired with {other}"),
        };
        let mut compressor = Stream::new(compressor_name, Options::default()).expect("compressor");
        let mut compressed = Vec::new();
        for chunk in payload.chunks(chunk_size) {
            compressed.extend(compressor.write(chunk).expect("compress chunk"));
        }
        compressed.extend(compressor.finish().expect("finish compressor"));

        let mut decompressor = Stream::new(name, Options::default()).expect("decompressor");
        let mut decoded = Vec::new();
        for chunk in compressed.chunks(chunk_size) {
            decoded.extend(decompressor.write(chunk).expect("decompress chunk"));
        }
        decoded.extend(decompressor.finish().expect("finish decompressor"));
        decoded
    }

    fn sample() -> Vec<u8> {
        // Compressible but not trivially so, and long enough that a chunk
        // boundary lands mid-block for at least one of the sizes below.
        b"the quick brown fox jumps over the lazy dog. \
          the quick brown fox jumps over the lazy dog. \
          pi-rust zlib streaming differential payload, repeated on purpose \
          so that deflate finds real back-references to encode."
            .repeat(6)
    }

    #[test]
    fn a_stream_decodes_what_the_one_shot_path_encodes() {
        let payload = sample();
        for (name, one_shot) in [
            (
                "createGunzip",
                crate::deflate::gzip_compress(&payload, None),
            ),
            (
                "createInflate",
                crate::deflate::zlib_compress(&payload, None),
            ),
            (
                "createInflateRaw",
                crate::deflate::deflate_raw(&payload, None),
            ),
        ] {
            let mut stream = Stream::new(name, Options::default()).expect("stream");
            let mut decoded = stream.write(&one_shot).expect("decode");
            decoded.extend(stream.finish().expect("finish"));
            assert_eq!(decoded, payload, "{name} did not decode the one-shot bytes");
        }
    }

    #[test]
    fn chunk_boundaries_do_not_change_the_output() {
        let payload = sample();
        for name in ["createGunzip", "createInflate", "createInflateRaw"] {
            for chunk_size in [1, 7, 64, 1000] {
                let decoded = round_trip_chunks(name, &payload, chunk_size);
                assert_eq!(
                    decoded, payload,
                    "{name} at chunk size {chunk_size} lost or reordered bytes"
                );
            }
        }
    }

    #[test]
    fn a_truncated_stream_is_a_buffer_error_at_flush() {
        let compressed = crate::deflate::gzip_compress(b"hello world", None);
        // Cut the stream in half: valid prefix, no trailer.
        let half = compressed[..compressed.len() / 2].to_vec();
        let mut stream = Stream::new("createGunzip", Options::default()).expect("stream");
        let _ = stream.write(&half);
        let error = stream
            .finish()
            .expect_err("a truncated gzip must not succeed");
        assert_eq!(error.code, "Z_BUF_ERROR");
    }

    #[test]
    fn a_corrupt_stream_is_a_data_error() {
        let mut compressed = crate::deflate::gzip_compress(b"hello world", None);
        // Corrupt the deflate body (past the 10-byte gzip header) so the
        // failure is "wrong bytes", not "not enough bytes".
        let last = compressed.len() - 12;
        compressed[last] ^= 0xFF;
        let mut stream = Stream::new("createGunzip", Options::default()).expect("stream");
        let error = stream
            .write(&compressed)
            .err()
            .or_else(|| stream.finish().err())
            .expect("a corrupt gzip must not decode");
        assert_eq!(error.code, "Z_DATA_ERROR");
    }

    #[test]
    fn a_registry_opens_writes_and_closes() {
        let registry = StreamRegistry::default();
        let handle = registry
            .open("createGzip", Options::default())
            .expect("open");
        let mut compressed = registry.write(handle, b"payload").expect("write");
        compressed.extend(registry.finish(handle).expect("finish"));
        let decoded = crate::deflate::gzip_decompress(&compressed, MAX_DECOMPRESSED_SIZE)
            .expect("the bytes are a real gzip stream");
        assert_eq!(decoded, b"payload");
        // The handle is gone after finish, so a second finish is refused
        // rather than silently answering for a stream that no longer exists.
        assert!(registry.finish(handle).is_err());
    }

    /// The gzip trailer is the only thing standing between "decoded" and
    /// "decoded the right bytes", and it is the part a corrupting proxy or a
    /// truncated upload is most likely to leave looking intact. A decoder
    /// that skipped it would report success on a payload it never verified.
    ///
    /// The failure necessarily lands on a *later* write than the one that
    /// carried the last body byte: the last eight bytes of a gzip member are
    /// indistinguishable from the trailer until the body has been seen to
    /// end, so they stay staged (see [`GZIP_TRAILER_LEN`]).
    #[test]
    fn a_gzip_trailer_that_disagrees_is_a_data_error() {
        let mut compressed = crate::deflate::gzip_compress(b"checksum me", None);
        let crc_at = compressed.len() - 8;
        compressed[crc_at] ^= 0xFF;
        let mut stream = Stream::new("createGunzip", Options::default()).expect("stream");
        let mut decoded = stream.write(&compressed[..crc_at]).expect("body decodes");
        let error = stream
            .write(&compressed[crc_at..])
            .err()
            .or_else(|| stream.finish().err())
            .expect("a wrong CRC must not be reported as success");
        assert_eq!(error.code, "Z_DATA_ERROR", "{error:?}");
        // The bytes that were decoded are still real output, which is what a
        // Transform pushes before the error destroys it.
        decoded.extend(stream.write(&[]).unwrap_or_default());
        assert_eq!(
            decoded, b"checksum me",
            "no byte may be lost before the error"
        );
    }

    /// The ceiling has to span the whole stream rather than one `write`. A
    /// decoder that counted only the current call's output would let a bomb
    /// through by splitting it; one that counted only the current call's
    /// input would let a few hundred bytes expand without bound.
    #[test]
    fn the_decompressed_ceiling_spans_every_chunk() {
        // ~4 MB of one byte deflates to a few hundred: the shape a
        // decompression bomb takes, fed in pieces.
        let bomb = vec![0x5Au8; 4 * 1024 * 1024];
        let compressed = crate::deflate::gzip_compress(&bomb, None);
        assert!(compressed.len() * 100 < bomb.len(), "fixture is not a bomb");
        let options = Options {
            max_output: Some(64 * 1024),
            ..Options::default()
        };
        let mut stream = Stream::new("createGunzip", options).expect("stream");
        let mut failure = None;
        for chunk in compressed.chunks(64) {
            if let Err(error) = stream.write(chunk) {
                failure = Some(error);
                break;
            }
        }
        let error = failure
            .or_else(|| stream.finish().err())
            .expect("the ceiling must stop the stream");
        assert_eq!(error.code, "Z_DATA_ERROR", "{error:?}");
        assert!(error.message.contains("limit"), "{error:?}");
        // Under the same ceiling the stream still decodes, so the cap
        // rejects on size rather than on the input.
        let options = Options {
            max_output: Some(bomb.len()),
            ..Options::default()
        };
        let mut stream = Stream::new("createGunzip", options).expect("stream");
        let mut decoded = stream.write(&compressed).expect("under the ceiling");
        decoded.extend(stream.finish().expect("finish"));
        assert_eq!(decoded.len(), bomb.len());
    }

    /// `unzip` is not `inflate` under another name, and the only way to know
    /// that is to measure it: `createUnzip()` reads a gzip stream *and* a
    /// zlib one, where `createInflate()` refuses the gzip with
    /// `Z_DATA_ERROR "incorrect header check"`. Bare DEFLATE it refuses too,
    /// because two bytes of magic are the whole of the check.
    #[test]
    fn unzip_sniffs_gzip_and_zlib_and_refuses_raw() {
        let payload = sample();
        for (name, one_shot) in [
            ("gzip", crate::deflate::gzip_compress(&payload, None)),
            ("zlib", crate::deflate::zlib_compress(&payload, None)),
        ] {
            let mut stream = Stream::new("createUnzip", Options::default()).expect("stream");
            let mut decoded = stream.write(&one_shot).expect("decode");
            decoded.extend(stream.finish().expect("finish"));
            assert_eq!(decoded, payload, "createUnzip could not read {name}");
        }
        let raw = crate::deflate::deflate_raw(&payload, None);
        let mut stream = Stream::new("createUnzip", Options::default()).expect("stream");
        let error = stream
            .write(&raw)
            .err()
            .or_else(|| stream.finish().err())
            .expect("bare DEFLATE is not one of the two containers");
        assert_eq!(error.code, "Z_DATA_ERROR", "{error:?}");
    }

    /// The sniff has to survive the boundary landing inside the two magic
    /// bytes, which is the case a two-byte peek gets wrong if it is done
    /// eagerly rather than on "enough bytes have arrived".
    #[test]
    fn the_sniff_waits_for_both_magic_bytes() {
        let payload = sample();
        let gzipped = crate::deflate::gzip_compress(&payload, None);
        let mut stream = Stream::new("createUnzip", Options::default()).expect("stream");
        // One byte is not enough to tell gzip from zlib, and answering on it
        // would commit the wrong codec for the rest of the stream.
        assert!(stream.write(&gzipped[..1]).expect("one byte").is_empty());
        let mut decoded = stream.write(&gzipped[1..]).expect("the rest");
        decoded.extend(stream.finish().expect("finish"));
        assert_eq!(decoded, payload);
    }

    #[test]
    fn an_unknown_stream_name_is_refused() {
        assert!(Stream::new("createNope", Options::default()).is_err());
    }
}
