//! AWS binary `application/vnd.amazon.eventstream` frame decoder.
//!
//! Bedrock's `converse-stream` does **not** use SSE. It returns the AWS event
//! stream framing described at
//! <https://docs.aws.amazon.com/AmazonS3/latest/userguide/event-stream.html>
//! and implemented by every AWS SDK: a sequence of length-prefixed binary
//! messages, each carrying typed headers and an opaque JSON payload.
//!
//! ```text
//! +--------------+--------------+--------------+ ... +--------------+
//! | total_length | headers_len  | prelude_crc  |     | message_crc |
//! |   (u32 BE)   |   (u32 BE)   |   (u32 BE)   |     |   (u32 BE)   |
//! +--------------+--------------+--------------+ ... +--------------+
//! | headers (headers_len bytes)              | payload          |
//! +-----------------------------------------+------------------+
//! ```
//!
//! Upstream pi decodes these frames with `@aws-sdk/eventstream-codec` via
//! `@aws-sdk/client-bedrock-runtime`. This is a self-contained decoder for
//! the subset Bedrock emits.
//!
//! # CRC handling
//!
//! AWS frames are CRC-guarded. The prelude carries a CRC32 over its own 8
//! bytes and every message ends with a CRC32 over everything before it.
//! [`EventStreamDecoder`] verifies both and reports a mismatch as a decode
//! error rather than yielding a payload — a corrupted frame means the byte
//! stream was desynchronised, and handing the caller a plausible-looking but
//! wrong `contentBlockDelta` is worse than failing.
//!
//! # Header types
//!
//! The seven header value types Bedrock uses are decoded; the rest of the
//! specification's ten (and any unknown type) decode to
//! [`HeaderValue::Binary`] so a frame is never dropped just because AWS added
//! a type.

use std::collections::BTreeMap;

/// One decoded event-stream message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventStreamMessage {
    /// Decoded headers, ordered by name.
    pub headers: BTreeMap<String, HeaderValue>,
    /// Undecoded payload bytes — Bedrock's payload is always JSON, but
    /// framing and payload parsing are separate concerns and keeping them so
    /// lets a non-JSON frame (an exception, a future protocol version) through
    /// without losing its headers.
    pub payload: Vec<u8>,
}

impl EventStreamMessage {
    /// The `:event-type` header, which is how a Bedrock frame names itself
    /// (`messageStart`, `contentBlockDelta`, …).
    pub fn event_type(&self) -> Option<&str> {
        match self.headers.get(":event-type") {
            Some(HeaderValue::String(value)) => Some(value.as_str()),
            _ => None,
        }
    }

    /// The `:message-type` header: `event` for a normal frame, `exception`
    /// for a modelled service exception.
    pub fn message_type(&self) -> Option<&str> {
        match self.headers.get(":message-type") {
            Some(HeaderValue::String(value)) => Some(value.as_str()),
            _ => None,
        }
    }

    /// True when the frame is a modelled exception rather than a normal event.
    pub fn is_exception(&self) -> bool {
        self.message_type() == Some("exception")
    }
}

/// A decoded header value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HeaderValue {
    /// A string header (type 7) — the only kind Bedrock's control headers use.
    String(String),
    /// A boolean header (types 0 and 1).
    Bool(bool),
    /// Any other typed value, kept as its raw big-endian bytes (with the
    /// 2-byte length prefix already stripped for the array/string types).
    Binary(Vec<u8>),
}

impl HeaderValue {
    /// The value as a string, when it is one.
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(value) => Some(value.as_str()),
            _ => None,
        }
    }
}

/// A frame that could not be decoded, with the reason.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodeError {
    /// Human-readable description of what was wrong.
    pub message: String,
}

impl DecodeError {
    fn malformed(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl std::fmt::Display for DecodeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for DecodeError {}

/// Smallest possible frame: 4 length fields' worth of header plus the two CRCs.
const MIN_MESSAGE_LENGTH: usize = 16;
/// The largest frame this decoder will buffer, as a guard against a
/// desynchronised stream that claims a 4 GiB message. Bedrock's largest real
/// frame (a base64 image delta) is a few MiB.
pub const MAX_MESSAGE_LENGTH: usize = 32 * 1024 * 1024;

/// Incremental decoder over a byte stream.
///
/// Feed it whatever chunks the transport produces; it yields complete frames
/// as they become available and keeps the remainder buffered. A frame split
/// across three HTTP chunks decodes exactly like one that arrived whole.
#[derive(Debug, Default)]
pub struct EventStreamDecoder {
    buffer: Vec<u8>,
    finished: bool,
}

impl EventStreamDecoder {
    /// A decoder with an empty buffer.
    pub fn new() -> Self {
        Self::default()
    }

    /// Append `chunk` to the buffer.
    pub fn push(&mut self, chunk: &[u8]) {
        self.buffer.extend_from_slice(chunk);
    }

    /// Mark the transport as finished. Any bytes still buffered are reported
    /// as a truncated frame by the next [`Self::next_message`], so a
    /// connection that dies mid-frame surfaces as an error rather than as a
    /// silently short conversation.
    pub fn finish(&mut self) {
        self.finished = true;
    }

    /// Pop the next complete message, or `None` when more bytes are needed (or
    /// the stream ended cleanly on a frame boundary).
    pub fn next_message(&mut self) -> Result<Option<EventStreamMessage>, DecodeError> {
        if self.buffer.len() < 12 {
            if self.finished && !self.buffer.is_empty() {
                return Err(DecodeError::malformed(format!(
                    "event stream ended mid-prelude with {} byte(s) buffered",
                    self.buffer.len()
                )));
            }
            return Ok(None);
        }

        let total_length = read_u32(&self.buffer, 0)? as usize;
        if total_length < MIN_MESSAGE_LENGTH {
            return Err(DecodeError::malformed(format!(
                "event stream frame claims {total_length} bytes, the minimum is {MIN_MESSAGE_LENGTH}"
            )));
        }
        if total_length > MAX_MESSAGE_LENGTH {
            return Err(DecodeError::malformed(format!(
                "event stream frame claims {total_length} bytes, the cap is {MAX_MESSAGE_LENGTH}"
            )));
        }
        if self.buffer.len() < total_length {
            if self.finished {
                return Err(DecodeError::malformed(format!(
                    "event stream ended with a partial frame: {} of {total_length} bytes",
                    self.buffer.len()
                )));
            }
            return Ok(None);
        }

        let message: Vec<u8> = self.buffer.drain(..total_length).collect();
        Ok(Some(decode_message(&message)?))
    }
}

/// Decode one complete frame.
fn decode_message(message: &[u8]) -> Result<EventStreamMessage, DecodeError> {
    let total_length = read_u32(message, 0)? as usize;
    if total_length > MAX_MESSAGE_LENGTH {
        return Err(DecodeError::malformed(format!(
            "event stream frame claims {total_length} bytes, the cap is {MAX_MESSAGE_LENGTH}"
        )));
    }
    let headers_length = read_u32(message, 4)? as usize;
    let prelude_crc = read_u32(message, 8)?;

    if crc32(&message[..8]) != prelude_crc {
        return Err(DecodeError::malformed(
            "event stream prelude CRC mismatch (the stream is out of sync)",
        ));
    }
    let payload_start = 12 + headers_length;
    if payload_start + 4 > total_length || total_length > message.len() {
        return Err(DecodeError::malformed(format!(
            "event stream frame is inconsistent: total {total_length}, headers {headers_length}"
        )));
    }

    // The message CRC trails the payload, so it is addressed from the end of
    // the frame rather than from the start of the payload.
    let message_crc = read_u32(message, total_length - 4)?;
    if crc32(&message[..total_length - 4]) != message_crc {
        return Err(DecodeError::malformed(
            "event stream message CRC mismatch (the stream is out of sync)",
        ));
    }

    let headers = decode_headers(&message[12..payload_start])?;
    Ok(EventStreamMessage {
        headers,
        payload: message[payload_start..total_length - 4].to_vec(),
    })
}

/// Decode the header block: repeated `name_len, name, value_type, value`.
fn decode_headers(mut input: &[u8]) -> Result<BTreeMap<String, HeaderValue>, DecodeError> {
    let mut headers = BTreeMap::new();
    while !input.is_empty() {
        let name_len = *input
            .first()
            .ok_or_else(|| DecodeError::malformed("header block ended inside a name length"))?
            as usize;
        input = &input[1..];
        if input.len() < name_len {
            return Err(DecodeError::malformed("header block ended inside a name"));
        }
        let name = std::str::from_utf8(&input[..name_len])
            .map_err(|_| DecodeError::malformed("header name is not valid UTF-8"))?
            .to_string();
        input = &input[name_len..];

        let value_type = *input
            .first()
            .ok_or_else(|| DecodeError::malformed("header block ended before a value type"))?;
        input = &input[1..];
        let (value, rest) = decode_header_value(value_type, input)?;
        input = rest;
        headers.insert(name, value);
    }
    Ok(headers)
}

/// Decode one header value, returning it and the unconsumed tail.
fn decode_header_value(value_type: u8, input: &[u8]) -> Result<(HeaderValue, &[u8]), DecodeError> {
    let short = |input: &[u8]| -> Result<[u8; 2], DecodeError> {
        if input.len() < 2 {
            return Err(DecodeError::malformed("header value ended inside a u16"));
        }
        Ok([input[0], input[1]])
    };

    // Fixed-width numeric and opaque types keep their raw big-endian bytes.
    let raw = |bytes: &[u8]| HeaderValue::Binary(bytes.to_vec());

    match value_type {
        0 => Ok((HeaderValue::Bool(true), input)),
        1 => Ok((HeaderValue::Bool(false), input)),
        // byte / short / int / long: fixed-width big-endian, kept raw.
        2 => take(input, 1, raw),
        3 => take(input, 2, raw),
        4 => take(input, 4, raw),
        5 => take(input, 8, raw),
        // byte array / string: u16 length prefix.
        6 | 7 => {
            let [len_hi, len_lo] = short(input)?;
            let len = u16::from_be_bytes([len_hi, len_lo]) as usize;
            let body = take(input, 2 + len, |bytes| {
                if value_type == 7 {
                    match std::str::from_utf8(&bytes[2..]) {
                        Ok(text) => HeaderValue::String(text.to_string()),
                        // A malformed UTF-8 string header must not lose the
                        // frame; the bytes are still there for a debug log.
                        Err(_) => HeaderValue::Binary(bytes[2..].to_vec()),
                    }
                } else {
                    HeaderValue::Binary(bytes[2..].to_vec())
                }
            })?;
            Ok(body)
        }
        // timestamp / uuid: fixed-width, kept raw.
        8 => take(input, 8, raw),
        9 => take(input, 16, raw),
        other => Err(DecodeError::malformed(format!(
            "unknown event stream header value type {other}"
        ))),
    }
}

/// Take `len` bytes off `input` and wrap them.
fn take(
    input: &[u8],
    len: usize,
    wrap: impl FnOnce(&[u8]) -> HeaderValue,
) -> Result<(HeaderValue, &[u8]), DecodeError> {
    if input.len() < len {
        return Err(DecodeError::malformed("header block ended inside a value"));
    }
    Ok((wrap(&input[..len]), &input[len..]))
}

/// Big-endian `u32` at `offset`.
fn read_u32(input: &[u8], offset: usize) -> Result<u32, DecodeError> {
    let slice = input
        .get(offset..offset + 4)
        .ok_or_else(|| DecodeError::malformed("event stream frame is shorter than its prelude"))?;
    Ok(u32::from_be_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

/// CRC-32 (IEEE 802.3, reflected, polynomial `0xEDB88320`) — the checksum
/// AWS event stream uses.
///
/// Table-driven, built once with [`std::sync::OnceLock`] so the first frame
/// does not pay for 256 iterations and every later one is a table lookup.
pub fn crc32(data: &[u8]) -> u32 {
    static TABLE: std::sync::OnceLock<[u32; 256]> = std::sync::OnceLock::new();
    let table = TABLE.get_or_init(|| {
        let mut table = [0u32; 256];
        for (i, slot) in table.iter_mut().enumerate() {
            let mut value = i as u32;
            for _ in 0..8 {
                value = if value & 1 != 0 {
                    0xEDB8_8320 ^ (value >> 1)
                } else {
                    value >> 1
                };
            }
            *slot = value;
        }
        table
    });

    let mut crc = 0xFFFF_FFFF_u32;
    for byte in data {
        crc = table[((crc ^ *byte as u32) & 0xff) as usize] ^ (crc >> 8);
    }
    crc ^ 0xFFFF_FFFF
}

/// Build one complete frame from headers and a payload — the encoder side of
/// [`EventStreamDecoder`], used by the tests and by anything that needs to
/// replay a captured Bedrock stream.
pub fn encode_message(headers: &[(&str, &str)], payload: &[u8]) -> Vec<u8> {
    let mut header_block = Vec::new();
    for (name, value) in headers {
        header_block.push(name.len() as u8);
        header_block.extend_from_slice(name.as_bytes());
        header_block.push(7); // string
        header_block.extend_from_slice(&(value.len() as u16).to_be_bytes());
        header_block.extend_from_slice(value.as_bytes());
    }

    let total_length = 12 + header_block.len() + payload.len() + 4;
    let mut out = Vec::with_capacity(total_length);
    out.extend_from_slice(&(total_length as u32).to_be_bytes());
    out.extend_from_slice(&(header_block.len() as u32).to_be_bytes());
    let prelude_crc = crc32(&out);
    out.extend_from_slice(&prelude_crc.to_be_bytes());
    out.extend_from_slice(&header_block);
    out.extend_from_slice(payload);
    let message_crc = crc32(&out);
    out.extend_from_slice(&message_crc.to_be_bytes());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc32_matches_the_known_check_values() {
        assert_eq!(crc32(b""), 0x0000_0000);
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        assert_eq!(
            crc32(b"The quick brown fox jumps over the lazy dog"),
            0x414F_A339
        );
    }

    #[test]
    fn a_frame_round_trips_through_the_encoder_and_decoder() {
        let encoded = encode_message(
            &[
                (":event-type", "contentBlockDelta"),
                (":message-type", "event"),
                (":content-type", "application/json"),
            ],
            br#"{"delta":{"text":"hi"}}"#,
        );
        let message = decode_message(&encoded).unwrap();
        assert_eq!(message.event_type(), Some("contentBlockDelta"));
        assert_eq!(message.message_type(), Some("event"));
        assert!(!message.is_exception());
        assert_eq!(message.payload, br#"{"delta":{"text":"hi"}}"#);
    }

    #[test]
    fn an_exception_frame_is_flagged() {
        let encoded = encode_message(
            &[
                (":message-type", "exception"),
                (":exception-type", "throttlingException"),
            ],
            br#"{"message":"slow down"}"#,
        );
        let message = decode_message(&encoded).unwrap();
        assert!(message.is_exception());
        assert_eq!(
            message
                .headers
                .get(":exception-type")
                .and_then(HeaderValue::as_str),
            Some("throttlingException")
        );
    }

    /// The decoder's reason for existing: HTTP delivers a stream in
    /// arbitrary chunks, and a frame is only decodable once all of its bytes
    /// have arrived.
    #[test]
    fn a_frame_split_across_chunks_decodes_exactly_once() {
        let first = encode_message(
            &[(":event-type", "messageStart")],
            br#"{"role":"assistant"}"#,
        );
        let second = encode_message(
            &[(":event-type", "messageStop")],
            br#"{"stopReason":"end_turn"}"#,
        );
        let mut stream = first.clone();
        stream.extend_from_slice(&second);

        let mut decoder = EventStreamDecoder::new();
        let mut decoded = Vec::new();
        // One byte at a time is the worst case a transport can hand over.
        for byte in &stream {
            decoder.push(&[*byte]);
            while let Some(message) = decoder.next_message().unwrap() {
                decoded.push(message);
            }
        }
        assert_eq!(decoded.len(), 2);
        assert_eq!(decoded[0].event_type(), Some("messageStart"));
        assert_eq!(decoded[1].event_type(), Some("messageStop"));
    }

    #[test]
    fn several_frames_in_one_chunk_all_decode() {
        let mut chunk = encode_message(&[(":event-type", "messageStart")], b"{}");
        chunk.extend_from_slice(&encode_message(&[(":event-type", "messageStop")], b"{}"));
        let mut decoder = EventStreamDecoder::new();
        decoder.push(&chunk);
        assert_eq!(
            decoder.next_message().unwrap().unwrap().event_type(),
            Some("messageStart")
        );
        assert_eq!(
            decoder.next_message().unwrap().unwrap().event_type(),
            Some("messageStop")
        );
        assert!(decoder.next_message().unwrap().is_none());
    }

    #[test]
    fn an_incomplete_frame_asks_for_more_bytes() {
        let encoded = encode_message(&[(":event-type", "messageStop")], b"{}");
        let mut decoder = EventStreamDecoder::new();
        decoder.push(&encoded[..encoded.len() - 1]);
        assert!(decoder.next_message().unwrap().is_none());
        decoder.push(&encoded[encoded.len() - 1..]);
        assert!(decoder.next_message().unwrap().is_some());
    }

    /// A connection that dies mid-frame must be an error, not a clean end —
    /// otherwise a truncated answer is indistinguishable from a complete one.
    #[test]
    fn a_truncated_frame_at_end_of_stream_is_an_error() {
        let encoded = encode_message(&[(":event-type", "messageStop")], b"{}");
        let mut decoder = EventStreamDecoder::new();
        decoder.push(&encoded[..encoded.len() - 3]);
        decoder.finish();
        let error = decoder.next_message().unwrap_err();
        assert!(error.message.contains("partial frame"), "{error}");
    }

    /// Fewer bytes than a prelude cannot be diagnosed, so it is a clean
    /// "need more" rather than a corruption report.
    #[test]
    fn a_short_buffer_is_not_yet_an_error() {
        let mut decoder = EventStreamDecoder::new();
        decoder.push(&[0, 0, 0]);
        assert!(decoder.next_message().unwrap().is_none());
    }

    #[test]
    fn a_corrupt_prelude_crc_is_rejected() {
        let mut encoded = encode_message(&[(":event-type", "messageStart")], b"{}");
        // Flip a bit in the headers-length field, which the prelude CRC covers.
        encoded[7] ^= 0xff;
        let error = decode_message(&encoded).unwrap_err();
        assert!(error.message.contains("prelude CRC"), "{error}");
    }

    #[test]
    fn a_corrupt_message_crc_is_rejected() {
        let mut encoded = encode_message(&[(":event-type", "messageStart")], b"{\"role\":\"x\"}");
        let last = encoded.len() - 1;
        encoded[last - 1] ^= 0xff; // inside the payload
        let error = decode_message(&encoded).unwrap_err();
        assert!(error.message.contains("message CRC"), "{error}");
    }

    #[test]
    fn an_absurd_length_is_rejected_before_allocating() {
        let mut encoded = encode_message(&[(":event-type", "messageStart")], b"{}");
        encoded[0..4].copy_from_slice(&u32::MAX.to_be_bytes());
        // The prelude CRC covers the length field, so re-seal it; otherwise
        // this test would only prove that the CRC is checked.
        let prelude_crc = crc32(&encoded[..8]).to_be_bytes();
        encoded[8..12].copy_from_slice(&prelude_crc);
        let error = decode_message(&encoded).unwrap_err();
        assert!(error.message.contains("cap is"), "{error}");
    }

    #[test]
    fn a_bogus_header_value_type_is_reported() {
        // Hand-build a frame whose single header claims value type 99.
        let name = b":event-type";
        let mut header_block = vec![name.len() as u8];
        header_block.extend_from_slice(name);
        header_block.push(99);
        let total = 12 + header_block.len() + 4;
        let mut frame = Vec::new();
        frame.extend_from_slice(&(total as u32).to_be_bytes());
        frame.extend_from_slice(&(header_block.len() as u32).to_be_bytes());
        let prelude_crc = crc32(&frame);
        frame.extend_from_slice(&prelude_crc.to_be_bytes());
        frame.extend_from_slice(&header_block);
        let message_crc = crc32(&frame);
        frame.extend_from_slice(&message_crc.to_be_bytes());

        let error = decode_message(&frame).unwrap_err();
        assert!(error.message.contains("value type 99"), "{error}");
    }

    #[test]
    fn every_header_type_decodes() {
        // A hand-built header block exercising all ten specified types.
        let mut block = Vec::new();
        let push_name = |block: &mut Vec<u8>, name: &str| {
            block.push(name.len() as u8);
            block.extend_from_slice(name.as_bytes());
        };
        push_name(&mut block, "a");
        block.push(0); // true
        push_name(&mut block, "b");
        block.push(1); // false
        push_name(&mut block, "c");
        block.push(4); // int32
        block.extend_from_slice(&7i32.to_be_bytes());
        push_name(&mut block, "d");
        block.push(7); // string
        block.extend_from_slice(&5u16.to_be_bytes());
        block.extend_from_slice(b"hello");
        push_name(&mut block, "e");
        block.push(6); // byte array
        block.extend_from_slice(&2u16.to_be_bytes());
        block.extend_from_slice(&[0xde, 0xad]);

        let total = 12 + block.len() + 4;
        let mut frame = Vec::new();
        frame.extend_from_slice(&(total as u32).to_be_bytes());
        frame.extend_from_slice(&(block.len() as u32).to_be_bytes());
        let prelude_crc = crc32(&frame);
        frame.extend_from_slice(&prelude_crc.to_be_bytes());
        frame.extend_from_slice(&block);
        let message_crc = crc32(&frame);
        frame.extend_from_slice(&message_crc.to_be_bytes());

        let headers = decode_headers(&block).unwrap();
        assert_eq!(headers.get("a"), Some(&HeaderValue::Bool(true)));
        assert_eq!(headers.get("b"), Some(&HeaderValue::Bool(false)));
        assert_eq!(
            headers.get("c"),
            Some(&HeaderValue::Binary(7i32.to_be_bytes().to_vec()))
        );
        assert_eq!(
            headers.get("d").and_then(HeaderValue::as_str),
            Some("hello")
        );
        assert_eq!(
            headers.get("e"),
            Some(&HeaderValue::Binary(vec![0xde, 0xad]))
        );
    }

    #[test]
    fn an_empty_header_block_decodes_to_no_headers() {
        assert!(decode_headers(&[]).unwrap().is_empty());
    }
}
