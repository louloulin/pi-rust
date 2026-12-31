//! A native [`ImageProcessor`] for `create_coding_tools`. Port of `images/**`.
//!
//! The TypeScript package prepares images with Photon (Rust compiled to WebAssembly) and offers three entry points:
//! `index.ts` (the processor over a given wasm module), `node.ts` (reads the module from the installed package and runs
//! it in a worker thread), and `cloudflare.ts` (imports the module as a Workers module). The wasm module, the worker
//! and the Workers import have no Rust counterpart: the `image` crate is native code, so there is nothing to load,
//! and [`NativeImages`] runs the work on tokio's blocking pool, which plays the worker thread's role of keeping the
//! executor free. `node-worker.ts`, `cloudflare.ts` and `photon-wasm.d.ts` are skipped for that reason.

use std::io::Cursor;

use async_trait::async_trait;
use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::PngEncoder;
use image::imageops::FilterType;
use image::{DynamicImage, ImageReader};

use crate::tools::image_processor::{
    base64_length, is_inline_image_type, to_base64, Dimensions, ImageLimits, ImageProcessor,
    PreparedImage, Resized,
};

pub mod exif;

pub use exif::exif_orientation;

/// JPEG qualities tried in order.
const JPEG_QUALITIES: [u8; 4] = [80, 70, 55, 40];

/// Options of [`NativeImages`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NativeImagesOptions {
    /// Prepare images on tokio's blocking pool, so a large photo does not hold an executor thread for the second or
    /// two decoding takes. Default `true`; `false` prepares them on the calling task.
    pub blocking: bool,
}

impl Default for NativeImagesOptions {
    fn default() -> Self {
        NativeImagesOptions { blocking: true }
    }
}

/// An [`ImageProcessor`] on the `image` crate, for `create_coding_tools`.
///
/// An image already upright, in a format providers take inline, and within the limits is returned as it is, once it
/// decodes. Otherwise it is turned upright by its EXIF orientation, scaled to the maximum width and height, and
/// encoded as PNG or JPEG at falling qualities (JPEG first for JPEG sources), then at smaller dimensions, 3/4 at a
/// time, until the base64 fits. Formats providers do not take inline (BMP) become PNG.
#[derive(Clone, Copy, Debug, Default)]
pub struct NativeImages {
    options: NativeImagesOptions,
}

impl NativeImages {
    /// A processor with `options`.
    pub fn new(options: NativeImagesOptions) -> Self {
        NativeImages { options }
    }
}

/// `NativeImages` with the default options, as a shared processor.
pub fn create_native_images() -> std::sync::Arc<dyn ImageProcessor> {
    std::sync::Arc::new(NativeImages::default())
}

#[async_trait]
impl ImageProcessor for NativeImages {
    async fn prepare(
        &self,
        bytes: Vec<u8>,
        mime_type: &str,
        limits: ImageLimits,
    ) -> Option<PreparedImage> {
        if !self.options.blocking {
            return prepare_image(&bytes, mime_type, &limits);
        }
        let mime_type = mime_type.to_owned();
        tokio::task::spawn_blocking(move || prepare_image(&bytes, &mime_type, &limits))
            .await
            .ok()
            .flatten()
    }
}

/// Prepare `bytes` on the calling thread; see [`NativeImages`].
pub fn prepare_image(bytes: &[u8], mime_type: &str, limits: &ImageLimits) -> Option<PreparedImage> {
    let orientation = exif_orientation(bytes);
    // Decoded even when it is returned as it is: a damaged file is an error, not an image the provider rejects.
    let decoded = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .ok()?
        .decode()
        .ok()?;
    if is_inline_image_type(mime_type)
        && orientation == 1
        && decoded.width() <= limits.max_width
        && decoded.height() <= limits.max_height
        && base64_length(bytes.len()) <= limits.max_bytes
    {
        return Some(PreparedImage {
            data: to_base64(bytes),
            mime_type: mime_type.to_owned(),
            resized: None,
            converted_from: None,
        });
    }
    // 8 bits per channel, and no alpha channel unless the image has one, which keeps PNG candidates small.
    let eight_bit = if decoded.color().has_alpha() {
        DynamicImage::ImageRgba8(decoded.to_rgba8())
    } else {
        DynamicImage::ImageRgb8(decoded.to_rgb8())
    };
    let image = orient(eight_bit, orientation);
    let (width, height) = (image.width(), image.height());
    let scale = 1f64
        .min(f64::from(limits.max_width) / f64::from(width))
        .min(f64::from(limits.max_height) / f64::from(height));
    let mut target = Dimensions {
        width: ((f64::from(width) * scale).round() as u32).max(1),
        height: ((f64::from(height) * scale).round() as u32).max(1),
    };
    loop {
        if let Some((data, encoded_type)) =
            encode_within(&image, target, limits.max_bytes, mime_type == "image/jpeg")
        {
            let resized = (target.width != width || target.height != height).then(|| Resized {
                from: Dimensions { width, height },
                to: target,
            });
            let converted_from = (encoded_type != mime_type).then(|| mime_type.to_owned());
            return Some(PreparedImage {
                data,
                mime_type: encoded_type.to_owned(),
                resized,
                converted_from,
            });
        }
        if target.width == 1 && target.height == 1 {
            return None;
        }
        target = Dimensions {
            width: ((f64::from(target.width) * 0.75).floor() as u32).max(1),
            height: ((f64::from(target.height) * 0.75).floor() as u32).max(1),
        };
    }
}

/// `image` turned upright for an EXIF `orientation`: 2 mirrors, 3 turns half way, 4 flips vertically, 5 transposes,
/// 6 turns a quarter clockwise, 7 anti-transposes, 8 turns a quarter counter-clockwise.
fn orient(image: DynamicImage, orientation: u8) -> DynamicImage {
    match orientation {
        2 => image.fliph(),
        3 => image.rotate180(),
        4 => image.flipv(),
        5 => image.rotate90().fliph(),
        6 => image.rotate90(),
        7 => image.rotate270().fliph(),
        8 => image.rotate270(),
        _ => image,
    }
}

/// `image` at `size` in the first encoding whose base64 fits `max_bytes`: PNG, then JPEG at falling qualities, or the
/// JPEG qualities first when `jpeg_first`; `None` if none fits.
fn encode_within(
    image: &DynamicImage,
    size: Dimensions,
    max_bytes: usize,
    jpeg_first: bool,
) -> Option<(String, &'static str)> {
    let scaled;
    let image = if size.width == image.width() && size.height == image.height() {
        image
    } else {
        scaled = image.resize_exact(size.width, size.height, FilterType::Lanczos3);
        &scaled
    };
    let png = || encode_png(image).map(|bytes| (bytes, "image/png"));
    let jpegs = JPEG_QUALITIES
        .iter()
        .map(|quality| move || encode_jpeg(image, *quality).map(|bytes| (bytes, "image/jpeg")));
    let mut candidates: Vec<Box<dyn Fn() -> Option<(Vec<u8>, &'static str)> + '_>> = Vec::new();
    if !jpeg_first {
        candidates.push(Box::new(png));
    }
    candidates.extend(
        jpegs.map(|jpeg| Box::new(jpeg) as Box<dyn Fn() -> Option<(Vec<u8>, &'static str)> + '_>),
    );
    if jpeg_first {
        candidates.push(Box::new(png));
    }
    for candidate in candidates {
        let Some((bytes, mime_type)) = candidate() else {
            continue;
        };
        if base64_length(bytes.len()) <= max_bytes {
            return Some((to_base64(&bytes), mime_type));
        }
    }
    None
}

fn encode_png(image: &DynamicImage) -> Option<Vec<u8>> {
    let mut buffer = Vec::new();
    image
        .write_with_encoder(PngEncoder::new(&mut buffer))
        .ok()?;
    Some(buffer)
}

/// JPEG has no alpha channel, so the image is flattened to RGB first.
fn encode_jpeg(image: &DynamicImage, quality: u8) -> Option<Vec<u8>> {
    let rgb = DynamicImage::ImageRgb8(image.to_rgb8());
    let mut buffer = Vec::new();
    rgb.write_with_encoder(JpegEncoder::new_with_quality(&mut buffer, quality))
        .ok()?;
    Some(buffer)
}
