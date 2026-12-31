//! Inline-image resizing — port of `utils/image-resize-core.ts` and
//! `formatDimensionNote` from `utils/image-resize.ts`.
//!
//! Upstream decodes with Photon (Rust/WASM) in a worker thread; this port
//! uses the `image` crate and is synchronous. Async callers go through
//! [`super::process::process_image_async`], which runs the work on
//! `spawn_blocking` so decoding never stalls the runtime.

use std::io::Cursor;

use ::image::codecs::jpeg::JpegEncoder;
use ::image::codecs::png::PngEncoder;
use ::image::imageops::FilterType;
use ::image::{DynamicImage, ImageReader};

use super::exif::{apply_orientation, exif_orientation, swaps_dimensions};

/// 4.5MB of base64 payload: headroom below Anthropic's 5MB limit.
pub const DEFAULT_MAX_BYTES: usize = 4_718_592; // 4.5 * 1024 * 1024
/// Default maximum width / height.
pub const DEFAULT_MAX_DIMENSION: u32 = 2000;
/// Default first JPEG quality tried.
pub const DEFAULT_JPEG_QUALITY: u8 = 80;

/// Resize limits (upstream `ImageResizeOptions` /
/// `ModelImageResizeOptions`). Every field falls back to the default when
/// `None`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ImageResizeOptions {
    /// Maximum width in pixels. Default 2000.
    pub max_width: Option<u32>,
    /// Maximum height in pixels. Default 2000.
    pub max_height: Option<u32>,
    /// Maximum base64-encoded payload size in bytes. Default 4.5MB.
    pub max_bytes: Option<usize>,
    /// First JPEG quality tried. Default 80.
    pub jpeg_quality: Option<u8>,
}

/// A resized (or passed-through) image (upstream `ResizedImage`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResizedImage {
    /// Base64 payload.
    pub data: String,
    /// MIME type of [`Self::data`].
    pub mime_type: String,
    /// Width after EXIF orientation, before resizing.
    pub original_width: u32,
    /// Height after EXIF orientation, before resizing.
    pub original_height: u32,
    /// Width of [`Self::data`].
    pub width: u32,
    /// Height of [`Self::data`].
    pub height: u32,
    /// Whether the image was re-encoded.
    pub was_resized: bool,
}

/// Base64 length of `len` raw bytes.
fn base64_len(len: usize) -> usize {
    len.div_ceil(3) * 4
}

/// Resize `input` to fit the max dimensions and the encoded size limit
/// (upstream `resizeImageInProcess`). `None` when the image cannot be decoded
/// or cannot be brought below `max_bytes`.
///
/// Strategy, as upstream:
/// 1. scale down to `max_width` x `max_height`;
/// 2. try PNG, then JPEG at qualities `[jpeg_quality, 85, 70, 55, 40]`, and
///    take the first candidate under the limit;
/// 3. otherwise shrink both dimensions to 75% and retry, down to 1x1.
///
/// An image already within every limit is returned as the original bytes —
/// upstream does the same, so its EXIF orientation is left to the provider.
pub fn resize_image(
    input: &[u8],
    mime_type: &str,
    options: &ImageResizeOptions,
) -> Option<ResizedImage> {
    let max_width = options.max_width.unwrap_or(DEFAULT_MAX_DIMENSION).max(1);
    let max_height = options.max_height.unwrap_or(DEFAULT_MAX_DIMENSION).max(1);
    let max_bytes = options.max_bytes.unwrap_or(DEFAULT_MAX_BYTES);
    let jpeg_quality = options
        .jpeg_quality
        .unwrap_or(DEFAULT_JPEG_QUALITY)
        .clamp(1, 100);
    let input_base64_size = base64_len(input.len());
    let orientation = exif_orientation(input);

    // Header-only probe first: an image already within the limits never
    // needs a full decode. Upstream decodes unconditionally; the outcome is
    // the same.
    let reader = ImageReader::new(Cursor::new(input))
        .with_guessed_format()
        .ok()?;
    let (raw_width, raw_height) = reader.into_dimensions().ok()?;
    let (original_width, original_height) = if swaps_dimensions(orientation) {
        (raw_height, raw_width)
    } else {
        (raw_width, raw_height)
    };

    if original_width <= max_width && original_height <= max_height && input_base64_size < max_bytes
    {
        let format = mime_type.split('/').nth(1).unwrap_or("png");
        return Some(ResizedImage {
            data: super::base64_encode(input),
            mime_type: if mime_type.is_empty() {
                format!("image/{format}")
            } else {
                mime_type.to_string()
            },
            original_width,
            original_height,
            width: original_width,
            height: original_height,
            was_resized: false,
        });
    }

    let image = decode_oriented(input, orientation)?;

    let mut target_width = original_width;
    let mut target_height = original_height;
    if target_width > max_width {
        target_height = scale_round(target_height, max_width, target_width);
        target_width = max_width;
    }
    if target_height > max_height {
        target_width = scale_round(target_width, max_height, target_height);
        target_height = max_height;
    }

    let mut quality_steps: Vec<u8> = Vec::with_capacity(5);
    for quality in [jpeg_quality, 85, 70, 55, 40] {
        if !quality_steps.contains(&quality) {
            quality_steps.push(quality);
        }
    }

    let mut current_width = target_width.max(1);
    let mut current_height = target_height.max(1);
    loop {
        let resized = image.resize_exact(current_width, current_height, FilterType::Lanczos3);
        // Candidates are tried in upstream's order; encoding stops at the
        // first one under the limit instead of encoding all of them.
        let candidates = std::iter::once(("image/png", None))
            .chain(quality_steps.iter().map(|q| ("image/jpeg", Some(*q))));
        for (candidate_mime, quality) in candidates {
            let encoded = match quality {
                None => encode_png(&resized),
                Some(quality) => encode_jpeg(&resized, quality),
            };
            let Some(encoded) = encoded else {
                continue;
            };
            if base64_len(encoded.len()) < max_bytes {
                return Some(ResizedImage {
                    data: super::base64_encode(&encoded),
                    mime_type: candidate_mime.to_string(),
                    original_width,
                    original_height,
                    width: current_width,
                    height: current_height,
                    was_resized: true,
                });
            }
        }

        if current_width == 1 && current_height == 1 {
            return None;
        }
        let next_width = shrink(current_width);
        let next_height = shrink(current_height);
        if next_width == current_width && next_height == current_height {
            return None;
        }
        current_width = next_width;
        current_height = next_height;
    }
}

/// Decode `bytes` and apply the EXIF `orientation`, normalized to 8 bits per
/// channel (Photon's RGBA8 model; keeps PNG candidates from growing to 16-bit).
pub(crate) fn decode_oriented(bytes: &[u8], orientation: u8) -> Option<DynamicImage> {
    let decoded = ::image::load_from_memory(bytes).ok()?;
    let decoded = if decoded.color().has_alpha() {
        DynamicImage::ImageRgba8(decoded.to_rgba8())
    } else {
        DynamicImage::ImageRgb8(decoded.to_rgb8())
    };
    Some(apply_orientation(decoded, orientation))
}

/// PNG-encode `image`.
pub(crate) fn encode_png(image: &DynamicImage) -> Option<Vec<u8>> {
    let mut buffer = Vec::new();
    image
        .write_with_encoder(PngEncoder::new(&mut buffer))
        .ok()?;
    Some(buffer)
}

/// JPEG-encode `image` at `quality`. JPEG has no alpha channel, so the image
/// is flattened to RGB first.
fn encode_jpeg(image: &DynamicImage, quality: u8) -> Option<Vec<u8>> {
    let rgb = DynamicImage::ImageRgb8(image.to_rgb8());
    let mut buffer = Vec::new();
    rgb.write_with_encoder(JpegEncoder::new_with_quality(&mut buffer, quality))
        .ok()?;
    Some(buffer)
}

/// `Math.round(value * numerator / denominator)`, at least 1.
fn scale_round(value: u32, numerator: u32, denominator: u32) -> u32 {
    let scaled = (f64::from(value) * f64::from(numerator) / f64::from(denominator)).round();
    (scaled as u32).max(1)
}

/// Upstream's 75% step: `max(1, floor(x * 0.75))`, with 1 staying 1.
fn shrink(value: u32) -> u32 {
    if value == 1 {
        1
    } else {
        ((f64::from(value) * 0.75).floor() as u32).max(1)
    }
}

/// The coordinate-mapping note for a resized image (upstream
/// `formatDimensionNote`). `None` when the image was not resized.
pub fn format_dimension_note(result: &ResizedImage) -> Option<String> {
    if !result.was_resized {
        return None;
    }
    let scale = f64::from(result.original_width) / f64::from(result.width);
    Some(format!(
        "[Image: original {}x{}, displayed at {}x{}. Multiply coordinates by {:.2} to map to original image.]",
        result.original_width, result.original_height, result.width, result.height, scale
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png(width: u32, height: u32) -> Vec<u8> {
        let image = DynamicImage::ImageRgb8(::image::RgbImage::from_pixel(
            width,
            height,
            ::image::Rgb([10, 20, 30]),
        ));
        encode_png(&image).expect("encodes")
    }

    #[test]
    fn small_image_passes_through() {
        let bytes = png(10, 5);
        let resized =
            resize_image(&bytes, "image/png", &ImageResizeOptions::default()).expect("resizes");
        assert!(!resized.was_resized);
        assert_eq!((resized.width, resized.height), (10, 5));
        assert_eq!(format_dimension_note(&resized), None);
    }

    #[test]
    fn oversized_image_is_scaled_to_the_max_dimension() {
        let bytes = png(400, 100);
        let options = ImageResizeOptions {
            max_width: Some(200),
            max_height: Some(200),
            ..ImageResizeOptions::default()
        };
        let resized = resize_image(&bytes, "image/png", &options).expect("resizes");
        assert!(resized.was_resized);
        assert_eq!((resized.width, resized.height), (200, 50));
        assert_eq!(
            format_dimension_note(&resized).as_deref(),
            Some("[Image: original 400x100, displayed at 200x50. Multiply coordinates by 2.00 to map to original image.]")
        );
    }
}
