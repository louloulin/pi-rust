//! Decoding that matches decoding the whole input at once (WHATWG UTF-8 with one U+FFFD per maximal
//! subpart) when the input arrives in pieces. Port of `env/decode.ts`; `encoding_rs` plays the role of
//! `TextDecoder`. BOM handling is turned off and a leading mark is dropped by the callers.

use encoding_rs::{Decoder, UTF_8};

/// A streaming decoder for a byte range; callers that start at the beginning of a file skip a leading
/// mark themselves (`rangeDecoder`).
pub struct RangeDecoder(Decoder);

pub fn range_decoder() -> RangeDecoder {
    RangeDecoder(UTF_8.new_decoder_without_bom_handling())
}

impl RangeDecoder {
    /// Decode `bytes`, holding back an incomplete character unless `last`.
    pub fn decode(&mut self, bytes: &[u8], last: bool) -> String {
        let capacity = self
            .0
            .max_utf8_buffer_length(bytes.len())
            .unwrap_or(bytes.len() * 3 + 8);
        let mut out = String::with_capacity(capacity);
        let _ = self.0.decode_to_string(bytes, &mut out, last);
        out
    }
}

/// Whether decoding the whole input drops its first three bytes as a byte-order mark.
pub fn starts_with_bom(first_bytes: &[u8]) -> bool {
    first_bytes.len() >= 3 && first_bytes[..3] == [0xef, 0xbb, 0xbf]
}

/// Decodes one stream chunk by chunk exactly like decoding all of it at once.
pub struct StreamDecoder {
    decoder: RangeDecoder,
    started: bool,
}

impl Default for StreamDecoder {
    fn default() -> Self {
        Self::new()
    }
}

impl StreamDecoder {
    pub fn new() -> Self {
        StreamDecoder {
            decoder: range_decoder(),
            started: false,
        }
    }

    /// Text for `bytes`, holding back an incomplete character.
    pub fn decode(&mut self, bytes: &[u8]) -> String {
        self.process(bytes, false)
    }

    /// The end of the stream.
    pub fn finish(&mut self) -> String {
        self.process(&[], true)
    }

    fn process(&mut self, bytes: &[u8], last: bool) -> String {
        let text = self.decoder.decode(bytes, last);
        if self.started || text.is_empty() {
            return text;
        }
        self.started = true;
        match text.strip_prefix('\u{feff}') {
            Some(rest) => rest.to_owned(),
            None => text,
        }
    }
}
