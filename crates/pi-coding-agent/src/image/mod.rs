//! Inline image pipeline: sniffing, EXIF orientation, resizing, format
//! conversion and tool-result normalization.
//!
//! Ports `packages/coding-agent/src/utils/{mime,exif-orientation,
//! image-resize-core,image-resize,image-process,image-convert,
//! tool-result-images}.ts`. Upstream decodes with Photon; this port uses the
//! `image` crate (PNG / JPEG / GIF / WebP / BMP decoders, PNG / JPEG
//! encoders).
//!
//! Upstream also reads a per-model resize profile
//! (`model.inputLimits.images.resize`); the Rust model metadata has no such
//! field, so every caller uses the built-in defaults
//! ([`ImageResizeOptions::default`]), which is also upstream's fallback.

use std::path::Path;

use pi_protocol::Content;

pub mod exif;
pub mod mime;
pub mod process;
pub mod resize;
pub mod tool_result;

pub use mime::{
    detect_supported_image_mime_type, detect_supported_image_mime_type_from_file,
    IMAGE_TYPE_SNIFF_BYTES,
};
pub use process::{process_image, process_image_async, ProcessImageOptions, ProcessedImage};
pub use resize::{format_dimension_note, resize_image, ImageResizeOptions, ResizedImage};
pub use tool_result::normalize_tool_result_images;

/// Text that replaces an image when `images.blockImages` is set (upstream
/// `sdk.ts` `convertToLlmWithBlockImages`).
pub const IMAGE_READING_DISABLED: &str = "Image reading is disabled.";

/// Note appended to a `read` image result when the current model has no
/// image input (upstream `getNonVisionImageNote`).
pub const NON_VISION_IMAGE_NOTE: &str =
    "[Current model does not support images. The image will be omitted from this request.]";

/// The `images.*` settings, read at call time so a mid-session change takes
/// effect on the next image (upstream reads `SettingsManager` per call).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImageSettings {
    /// `images.autoResize`, default `true`.
    pub auto_resize: bool,
    /// `images.blockImages`, default `false`.
    pub block_images: bool,
}

impl Default for ImageSettings {
    fn default() -> Self {
        Self {
            auto_resize: true,
            block_images: false,
        }
    }
}

impl ImageSettings {
    /// Load from the (trust-aware) settings files for `cwd`.
    pub fn load(cwd: &Path) -> Self {
        let settings = crate::config::load_settings(&crate::config::ConfigSources::discover(cwd));
        Self {
            auto_resize: settings.image_auto_resize(),
            block_images: settings.block_images(),
        }
    }

    /// [`ProcessImageOptions`] for these settings.
    pub fn process_options(&self) -> ProcessImageOptions {
        ProcessImageOptions {
            auto_resize: self.auto_resize,
            resize: None,
        }
    }
}

/// Replace every image block with [`IMAGE_READING_DISABLED`], collapsing
/// consecutive placeholders into one (upstream's `blockImages` filter).
/// Returns `None` when `content` has no image.
pub fn block_images(content: &[Content]) -> Option<Vec<Content>> {
    if !content
        .iter()
        .any(|block| matches!(block, Content::Image(_)))
    {
        return None;
    }
    let mut out: Vec<Content> = Vec::with_capacity(content.len());
    for block in content {
        let block = match block {
            Content::Image(_) => Content::text(IMAGE_READING_DISABLED),
            other => other.clone(),
        };
        let duplicate = matches!(
            (&block, out.last()),
            (Content::Text(current), Some(Content::Text(previous)))
                if current.text == IMAGE_READING_DISABLED && previous.text == IMAGE_READING_DISABLED
        );
        if !duplicate {
            out.push(block);
        }
    }
    Some(out)
}

/// Normalize prompt images before they are sent (upstream
/// `AgentSession._normalizePromptImages`): resize per `images.autoResize`
/// with the model's resize profile (always the defaults here, see the module
/// docs). Returns the images to send and the hint lines to append to the
/// prompt; an image that cannot be processed is dropped and its
/// `[Image omitted: …]` message becomes a hint.
///
/// Under `images.blockImages` the images are dropped and a single
/// `Image reading is disabled.` hint takes their place (upstream's
/// request-time filter, applied here because the port has no such seam).
pub fn normalize_prompt_images(
    images: Vec<pi_protocol::ImageContent>,
    settings: &ImageSettings,
) -> (Vec<pi_protocol::ImageContent>, Vec<String>) {
    use base64::Engine as _;
    if images.is_empty() {
        return (images, Vec::new());
    }
    if settings.block_images {
        return (Vec::new(), vec![IMAGE_READING_DISABLED.to_string()]);
    }
    let options = settings.process_options();
    let mut normalized = Vec::with_capacity(images.len());
    let mut hints = Vec::new();
    for image in images {
        let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(image.data.trim()) else {
            hints.push(process::CONVERT_FAILED_MESSAGE.to_string());
            continue;
        };
        match process_image(&bytes, &image.mime_type, &options) {
            ProcessedImage::Ok {
                data,
                mime_type,
                hints: image_hints,
            } => {
                normalized.push(pi_protocol::ImageContent { mime_type, data });
                hints.extend(image_hints);
            }
            ProcessedImage::Omitted { message } => hints.push(message),
        }
    }
    (normalized, hints)
}

/// Standard base64 (with padding), as Node's `toString("base64")`.
pub(crate) fn base64_encode(bytes: &[u8]) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

/// `pi-tui`'s [`pi_tui::ImageTranscoder`]: base64 image data of any supported
/// format to base64 PNG, for kitty-protocol terminals that only draw PNG.
pub fn transcode_base64_to_png(data: &str, _mime_type: &str) -> Option<String> {
    use base64::Engine as _;
    let engine = base64::engine::general_purpose::STANDARD;
    let bytes = engine.decode(data.trim()).ok()?;
    process::convert_image_bytes_to_png(&bytes).map(|png| engine.encode(png))
}
