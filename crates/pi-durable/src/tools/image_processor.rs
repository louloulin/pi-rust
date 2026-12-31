//! What `read` needs to give the model an image. Port of `tools/image-processor.ts`.

use async_trait::async_trait;
use base64::Engine;

/// Limits an image the model sees must keep; the defaults below are the coding agent's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ImageLimits {
    /// Pixels. Default 2000.
    pub max_width: u32,
    /// Pixels. Default 2000.
    pub max_height: u32,
    /// Bytes of base64. Default 4.5 MiB, below Anthropic's 5 MB.
    pub max_bytes: usize,
}

/// `ImageLimits` of the coding agent.
pub const DEFAULT_IMAGE_LIMITS: ImageLimits = ImageLimits {
    max_width: 2000,
    max_height: 2000,
    max_bytes: 4_718_592,
};

impl Default for ImageLimits {
    fn default() -> Self {
        DEFAULT_IMAGE_LIMITS
    }
}

/// Pixel dimensions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Dimensions {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
}

/// An image that was resized: its size before and after, for the model to map coordinates back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Resized {
    /// Size before.
    pub from: Dimensions,
    /// Size after.
    pub to: Dimensions,
}

/// An image the model can take: a supported format, within the limits, as base64.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreparedImage {
    /// Base64.
    pub data: String,
    /// MIME type of `data`.
    pub mime_type: String,
    /// Set when the image was resized.
    pub resized: Option<Resized>,
    /// The original format, set when it differs from `mime_type`: BMP becomes PNG, a large PNG may become JPEG.
    pub converted_from: Option<String>,
}

/// Decodes, orients, resizes, and re-encodes images so the model can take them. `read` uses one when given; without
/// one, it passes supported images within the byte limit through as they are. [`crate::images`] provides a native one.
#[async_trait]
pub trait ImageProcessor: Send + Sync {
    /// The image, prepared to fit `limits`, or `None` when it cannot be decoded or made to fit. Async, so a processor
    /// can do the work off the executor.
    async fn prepare(
        &self,
        bytes: Vec<u8>,
        mime_type: &str,
        limits: ImageLimits,
    ) -> Option<PreparedImage>;
}

/// Formats every provider takes inline; others, such as BMP, need converting.
pub const INLINE_IMAGE_TYPES: [&str; 4] = ["image/png", "image/jpeg", "image/gif", "image/webp"];

/// Whether providers take `mime_type` inline.
pub fn is_inline_image_type(mime_type: &str) -> bool {
    INLINE_IMAGE_TYPES.contains(&mime_type)
}

/// Standard base64 of `bytes`.
pub fn to_base64(bytes: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

/// The length of the base64 of `byte_length` bytes.
pub fn base64_length(byte_length: usize) -> usize {
    byte_length.div_ceil(3) * 4
}
