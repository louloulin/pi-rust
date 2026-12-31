//! Image normalization for inline provider use — port of
//! `utils/image-process.ts` (plus `convertImageBytesToPng` from
//! `utils/image-convert.ts`).
//!
//! PNG / JPEG / GIF / WebP pass through (optionally resized); anything else
//! the sniffer accepts (BMP) is decoded, EXIF-oriented and re-encoded as PNG.

use super::exif::exif_orientation;
use super::resize::{
    decode_oriented, encode_png, format_dimension_note, resize_image, ImageResizeOptions,
};

/// Options for [`process_image`] (upstream `ProcessImageOptions`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProcessImageOptions {
    /// Resize to the inline provider limits. Default `true`.
    pub auto_resize: bool,
    /// Resize limits; `None` uses the defaults.
    pub resize: Option<ImageResizeOptions>,
}

impl Default for ProcessImageOptions {
    fn default() -> Self {
        Self {
            auto_resize: true,
            resize: None,
        }
    }
}

/// Outcome of [`process_image`] (upstream `ProcessImageResult`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProcessedImage {
    /// The image to send.
    Ok {
        /// Base64 payload.
        data: String,
        /// MIME type of `data`.
        mime_type: String,
        /// Notes for the model (format conversion, coordinate mapping).
        hints: Vec<String>,
    },
    /// The image cannot be sent; `message` explains why.
    Omitted {
        /// Upstream's `[Image omitted: …]` text.
        message: String,
    },
}

/// Message when an image cannot be converted to an inline format.
pub const CONVERT_FAILED_MESSAGE: &str =
    "[Image omitted: could not be converted to a supported inline image format.]";
/// Message when an image cannot be brought under the size limit.
pub const RESIZE_FAILED_MESSAGE: &str =
    "[Image omitted: could not be resized below the inline image size limit.]";

/// MIME without parameters, lowercased (upstream `baseMimeType`).
fn base_mime_type(mime_type: &str) -> String {
    mime_type
        .split(';')
        .next()
        .unwrap_or(mime_type)
        .trim()
        .to_ascii_lowercase()
}

/// The inline MIME types providers accept unchanged (upstream
/// `normalizeSupportedImageMimeType`).
fn normalize_supported_image_mime_type(mime_type: &str) -> Option<&'static str> {
    match base_mime_type(mime_type).as_str() {
        "image/png" => Some("image/png"),
        "image/jpeg" | "image/jpg" => Some("image/jpeg"),
        "image/gif" => Some("image/gif"),
        "image/webp" => Some("image/webp"),
        _ => None,
    }
}

/// Decode, apply EXIF orientation and re-encode as PNG (upstream
/// `convertImageBytesToPng`).
pub fn convert_image_bytes_to_png(bytes: &[u8]) -> Option<Vec<u8>> {
    let image = decode_oriented(bytes, exif_orientation(bytes))?;
    encode_png(&image)
}

fn conversion_hint(from: Option<&str>, to: &str) -> Option<String> {
    match from {
        Some(from) if from != to => Some(format!("[Image converted from {from} to {to}.]")),
        _ => None,
    }
}

/// Normalize an image for inline use (upstream `processImage`). CPU-bound;
/// async callers use [`process_image_async`].
pub fn process_image(
    bytes: &[u8],
    mime_type: &str,
    options: &ProcessImageOptions,
) -> ProcessedImage {
    let converted;
    let (normalized_bytes, normalized_mime, converted_from): (&[u8], &str, Option<String>) =
        match normalize_supported_image_mime_type(mime_type) {
            Some(mime) => (bytes, mime, None),
            None => match convert_image_bytes_to_png(bytes) {
                Some(png) => {
                    converted = png;
                    (&converted, "image/png", Some(base_mime_type(mime_type)))
                }
                None => {
                    return ProcessedImage::Omitted {
                        message: CONVERT_FAILED_MESSAGE.to_string(),
                    }
                }
            },
        };

    if options.auto_resize {
        let resize = options.resize.unwrap_or_default();
        let Some(resized) = resize_image(normalized_bytes, normalized_mime, &resize) else {
            return ProcessedImage::Omitted {
                message: RESIZE_FAILED_MESSAGE.to_string(),
            };
        };
        let mut hints = Vec::new();
        hints.extend(conversion_hint(
            converted_from.as_deref(),
            &resized.mime_type,
        ));
        hints.extend(format_dimension_note(&resized));
        return ProcessedImage::Ok {
            data: resized.data,
            mime_type: resized.mime_type,
            hints,
        };
    }

    ProcessedImage::Ok {
        data: super::base64_encode(normalized_bytes),
        mime_type: normalized_mime.to_string(),
        hints: conversion_hint(converted_from.as_deref(), normalized_mime)
            .into_iter()
            .collect(),
    }
}

/// [`process_image`] on the blocking pool, so decoding and re-encoding never
/// stall the async runtime (upstream runs Photon in a worker thread). Falls
/// back to running inline when there is no tokio runtime.
pub async fn process_image_async(
    bytes: Vec<u8>,
    mime_type: String,
    options: ProcessImageOptions,
) -> ProcessedImage {
    if tokio::runtime::Handle::try_current().is_err() {
        return process_image(&bytes, &mime_type, &options);
    }
    match tokio::task::spawn_blocking(move || process_image(&bytes, &mime_type, &options)).await {
        Ok(processed) => processed,
        // A panic inside the codec is treated like a decode failure.
        Err(_) => ProcessedImage::Omitted {
            message: CONVERT_FAILED_MESSAGE.to_string(),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bmp_is_converted_to_png_with_a_hint() {
        let image = ::image::DynamicImage::ImageRgb8(::image::RgbImage::from_pixel(
            4,
            3,
            ::image::Rgb([1, 2, 3]),
        ));
        let mut bmp = Vec::new();
        image
            .write_to(
                &mut std::io::Cursor::new(&mut bmp),
                ::image::ImageFormat::Bmp,
            )
            .expect("encodes bmp");
        match process_image(&bmp, "image/bmp", &ProcessImageOptions::default()) {
            ProcessedImage::Ok {
                mime_type, hints, ..
            } => {
                assert_eq!(mime_type, "image/png");
                assert_eq!(
                    hints,
                    vec!["[Image converted from image/bmp to image/png.]"]
                );
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn undecodable_bytes_are_omitted() {
        assert_eq!(
            process_image(
                b"BMnot really",
                "image/bmp",
                &ProcessImageOptions::default()
            ),
            ProcessedImage::Omitted {
                message: CONVERT_FAILED_MESSAGE.to_string()
            }
        );
    }
}
