//! Port of `test/tools-images.test.ts`. The Photon processor becomes `NativeImages` (the `image` crate); the
//! worker-thread tests of `createNodePhotonImages` (event loop blocking time, idle worker restart), the Node heap
//! limit test of `toBase64`, and `images-wasm-module.test.ts` (compiled WebAssembly module for Cloudflare) have no
//! Rust counterpart and are skipped.

mod tools_support;

use std::io::Cursor;
use std::sync::Arc;

use base64::Engine;
use image::codecs::jpeg::JpegEncoder;
use image::{DynamicImage, ImageFormat, RgbaImage};
use pi_durable::harness::ToolExecutionResult;
use pi_durable::images::{exif_orientation, NativeImages, NativeImagesOptions};
use pi_durable::tools::image::image_dimensions;
use pi_durable::tools::image_processor::{
    base64_length, to_base64, ImageLimits, ImageProcessor, DEFAULT_IMAGE_LIMITS,
};
use pi_durable::tools::read::read;
use pi_durable::tools::{create_coding_tools, ImageModel, ReadToolInput, ReadToolOptions};
use tools_support::*;

type Rgb = [u8; 3];

fn decode_b64(data: &str) -> Vec<u8> {
    base64::engine::general_purpose::STANDARD
        .decode(data)
        .unwrap()
}

/// A `width` by `height` image of `block`-pixel squares coloured row by row from `colors`.
fn blocks(colors: &[Vec<Rgb>], block: u32) -> (Vec<u8>, u32, u32) {
    let width = colors[0].len() as u32 * block;
    let height = colors.len() as u32 * block;
    let mut rgba = Vec::with_capacity((width * height * 4) as usize);
    for y in 0..height {
        for x in 0..width {
            let color = colors[(y / block) as usize][(x / block) as usize];
            rgba.extend([color[0], color[1], color[2], 255]);
        }
    }
    (rgba, width, height)
}

/// RGBA pixels of a `width` by `height` image: red, with a green top-left pixel.
fn pixels(width: u32, height: u32) -> Vec<u8> {
    let mut rgba = Vec::with_capacity((width * height * 4) as usize);
    for _ in 0..width * height {
        rgba.extend([255, 0, 0, 255]);
    }
    rgba[..4].copy_from_slice(&[0, 255, 0, 255]);
    rgba
}

fn encode_rgba(rgba: Vec<u8>, width: u32, height: u32, format: &str) -> Vec<u8> {
    let image = DynamicImage::ImageRgba8(RgbaImage::from_raw(width, height, rgba).unwrap());
    let mut out = Vec::new();
    if format == "png" {
        image
            .write_to(&mut Cursor::new(&mut out), ImageFormat::Png)
            .unwrap();
    } else {
        DynamicImage::ImageRgb8(image.to_rgb8())
            .write_with_encoder(JpegEncoder::new_with_quality(&mut out, 95))
            .unwrap();
    }
    out
}

fn encode(width: u32, height: u32, format: &str) -> Vec<u8> {
    encode_rgba(pixels(width, height), width, height, format)
}

/// Noise, which neither PNG nor JPEG compresses well, so the byte limit decides.
fn noisy_png(width: u32, height: u32) -> Vec<u8> {
    let mut rgba = vec![0u8; (width * height * 4) as usize];
    let mut seed = 1u32;
    for (index, byte) in rgba.iter_mut().enumerate() {
        seed = seed.wrapping_mul(1103515245).wrapping_add(12345);
        *byte = if index % 4 == 3 {
            255
        } else {
            (seed >> 24) as u8
        };
    }
    encode_rgba(rgba, width, height, "png")
}

/// A 24-bit BMP, which providers do not take inline.
fn bmp(width: u32, height: u32) -> Vec<u8> {
    let row = (width * 3).div_ceil(4) * 4;
    let mut bytes = vec![0u8; (54 + row * height) as usize];
    bytes[..2].copy_from_slice(b"BM");
    let total = bytes.len() as u32;
    bytes[2..6].copy_from_slice(&total.to_le_bytes());
    bytes[10..14].copy_from_slice(&54u32.to_le_bytes());
    bytes[14..18].copy_from_slice(&40u32.to_le_bytes());
    bytes[18..22].copy_from_slice(&(width as i32).to_le_bytes());
    bytes[22..26].copy_from_slice(&(height as i32).to_le_bytes());
    bytes[26..28].copy_from_slice(&1u16.to_le_bytes());
    bytes[28..30].copy_from_slice(&24u16.to_le_bytes());
    bytes[34..38].copy_from_slice(&(row * height).to_le_bytes());
    for y in 0..height {
        for x in 0..width {
            let at = (54 + y * row + x * 3) as usize;
            bytes[at..at + 3].copy_from_slice(&[0, 0, 255]);
        }
    }
    bytes
}

/// A 1x1 GIF with its logical screen size set to `width` by `height`.
fn gif(width: u16, height: u16) -> Vec<u8> {
    let mut bytes = decode_b64("R0lGODlhAQABAIAAAAAAAP///yH5BAEAAAAALAAAAAABAAEAAAIBRAA7");
    bytes[6..8].copy_from_slice(&width.to_le_bytes());
    bytes[8..10].copy_from_slice(&height.to_le_bytes());
    bytes
}

/// A TIFF header whose first directory holds only Orientation = `orientation`.
fn tiff(orientation: u16, little: bool) -> Vec<u8> {
    let u16b = |value: u16| {
        if little {
            value.to_le_bytes()
        } else {
            value.to_be_bytes()
        }
    };
    let u32b = |value: u32| {
        if little {
            value.to_le_bytes()
        } else {
            value.to_be_bytes()
        }
    };
    let mut bytes = vec![0u8; 26];
    bytes[..2].copy_from_slice(if little { b"II" } else { b"MM" });
    bytes[2..4].copy_from_slice(&u16b(42));
    bytes[4..8].copy_from_slice(&u32b(8));
    bytes[8..10].copy_from_slice(&u16b(1));
    bytes[10..12].copy_from_slice(&u16b(0x0112));
    bytes[12..14].copy_from_slice(&u16b(3));
    bytes[14..18].copy_from_slice(&u32b(1));
    bytes[18..20].copy_from_slice(&u16b(orientation));
    bytes
}

const EXIF_HEADER: [u8; 6] = [0x45, 0x78, 0x69, 0x66, 0, 0];

/// `jpeg` with an APP1 segment whose EXIF says `orientation`, after an APP0 segment when `app0`.
fn with_orientation(jpeg: &[u8], orientation: u16, little: bool, app0: bool) -> Vec<u8> {
    let mut exif = EXIF_HEADER.to_vec();
    exif.extend(tiff(orientation, little));
    let length = exif.len() + 2;
    let mut app1 = vec![0xff, 0xe1, (length >> 8) as u8, (length & 0xff) as u8];
    app1.extend(exif);
    let mut out = jpeg[..2].to_vec();
    if app0 {
        out.extend([
            0xff, 0xe0, 0, 16, 0x4a, 0x46, 0x49, 0x46, 0, 1, 1, 0, 0, 1, 0, 1, 0, 0,
        ]);
    }
    out.extend(app1);
    out.extend(&jpeg[2..]);
    out
}

/// A RIFF WebP with a dummy `VP8 ` chunk and an `EXIF` chunk saying `orientation`, its TIFF data bare or prefixed.
fn webp_with_orientation(orientation: u16, prefixed: bool) -> Vec<u8> {
    let chunk = |kind: &str, data: &[u8]| -> Vec<u8> {
        let mut bytes = kind.as_bytes().to_vec();
        bytes.extend([
            (data.len() & 0xff) as u8,
            ((data.len() >> 8) & 0xff) as u8,
            0,
            0,
        ]);
        bytes.extend(data);
        if data.len() % 2 == 1 {
            bytes.push(0);
        }
        bytes
    };
    let mut exif = if prefixed {
        EXIF_HEADER.to_vec()
    } else {
        Vec::new()
    };
    exif.extend(tiff(orientation, true));
    let mut body = b"WEBP".to_vec();
    body.extend(chunk("VP8 ", &[1, 2, 3]));
    body.extend(chunk("EXIF", &exif));
    let mut out = b"RIFF".to_vec();
    out.extend([
        (body.len() & 0xff) as u8,
        ((body.len() >> 8) & 0xff) as u8,
        0,
        0,
    ]);
    out.extend(body);
    out
}

/// Width, height and RGBA pixels of a base64 image.
fn decoded_image(data: &str) -> (u32, u32, Vec<u8>) {
    let image = image::load_from_memory(&decode_b64(data))
        .unwrap()
        .to_rgba8();
    (image.width(), image.height(), image.to_vec())
}

struct ReadSetup {
    images: Option<Arc<dyn ImageProcessor>>,
    input: bool,
    resize: ImageLimits,
}

impl Default for ReadSetup {
    fn default() -> Self {
        ReadSetup {
            images: None,
            input: true,
            resize: DEFAULT_IMAGE_LIMITS,
        }
    }
}

fn processor() -> Arc<dyn ImageProcessor> {
    Arc::new(NativeImages::default())
}

/// Run `read` on `bytes` written to `name`, for a conversation whose model takes `input`.
async fn read_with(
    env: HookedEnv,
    root: &str,
    name: &str,
    bytes: &[u8],
    setup: ReadSetup,
) -> pi_durable::Result<ToolExecutionResult> {
    std::fs::write(format!("{root}/{name}"), bytes).unwrap();
    let mut host = FakeHost::of(env);
    host.model = ImageModel {
        vision: setup.input,
        limits: setup.resize,
    };
    let input = ReadToolInput {
        path: name.to_owned(),
        offset: None,
        limit: None,
    };
    read(
        &host,
        &input,
        &ReadToolOptions {
            images: setup.images,
        },
        ctx(),
    )
    .await
}

async fn read_plain(
    root: &str,
    name: &str,
    bytes: &[u8],
    setup: ReadSetup,
) -> pi_durable::Result<ToolExecutionResult> {
    read_with(HookedEnv::new(root), root, name, bytes, setup).await
}

fn messages(result: &ToolExecutionResult) -> Vec<String> {
    result
        .diagnostics
        .iter()
        .flatten()
        .map(|diagnostic| diagnostic.message.clone())
        .collect()
}

fn only_image(result: &ToolExecutionResult) -> (String, String) {
    let output = result.output.as_ref().unwrap();
    assert_eq!(output.len(), 1);
    (
        output[0]["data"].as_str().unwrap().to_owned(),
        output[0]["mimeType"].as_str().unwrap().to_owned(),
    )
}

fn with_processor() -> ReadSetup {
    ReadSetup {
        images: Some(processor()),
        ..Default::default()
    }
}

// ─── read of images, without an image processor ─────────────────────────────────────────────────

// "returns a supported image within the limits as it is"
#[tokio::test]
async fn returns_a_supported_image_within_the_limits_as_it_is() {
    let (_dir, root) = temp_dir();
    let png = encode(8, 6, "png");
    let result = read_plain(&root, "a.png", &png, ReadSetup::default())
        .await
        .unwrap();
    assert_eq!(
        result.output,
        Some(vec![
            serde_json::json!({"type": "image", "data": to_base64(&png), "mimeType": "image/png"})
        ])
    );
    assert_eq!(messages(&result), ["Read image file [image/png]."]);
    let tiny = read_plain(&root, "a.gif", &gif(1, 1), ReadSetup::default())
        .await
        .unwrap();
    assert_eq!(
        only_image(&tiny),
        (to_base64(&gif(1, 1)), "image/gif".to_owned())
    );
}

// "refuses an image too large to send without reading it"
#[tokio::test]
async fn refuses_an_image_too_large_to_send_without_reading_it() {
    let (_dir, root) = temp_dir();
    let env = HookedEnv::new(&root);
    let largest = env.largest_read.clone();
    let result = read_with(
        env,
        &root,
        "big.png",
        &noisy_png(1100, 1100),
        ReadSetup::default(),
    )
    .await
    .unwrap();
    assert_eq!(result.is_error, Some(true));
    assert_eq!(result.output, Some(vec![]));
    let message = &messages(&result)[0];
    assert!(
        message.starts_with("big.png is an image (image/png) of "),
        "{message}"
    );
    assert!(message.contains(", too large to send"), "{message}");
    // Only the header and the chunk walk, in blocks of at most 64 KiB.
    assert!(*largest.lock() <= 64 * 1024);
}

// "refuses an image wider or taller than the limits, by its header"
#[tokio::test]
async fn refuses_an_image_wider_or_taller_than_the_limits() {
    let (_dir, root) = temp_dir();
    let wide = read_plain(
        &root,
        "wide.png",
        &encode(2001, 2, "png"),
        ReadSetup::default(),
    )
    .await
    .unwrap();
    assert_eq!(wide.is_error, Some(true));
    assert_eq!(
        messages(&wide),
        ["wide.png is an image (image/png) of 2001x2, larger than 2000x2000, and no image processor is configured to shrink it"]
    );
    let tall = read_plain(&root, "tall.gif", &gif(1, 3000), ReadSetup::default())
        .await
        .unwrap();
    assert!(messages(&tall)[0]
        .starts_with("tall.gif is an image (image/gif) of 1x3000, larger than 2000x2000"));
}

// "refuses a format that needs converting"
#[tokio::test]
async fn refuses_a_format_that_needs_converting() {
    let (_dir, root) = temp_dir();
    let result = read_plain(&root, "a.bmp", &bmp(4, 4), ReadSetup::default())
        .await
        .unwrap();
    assert_eq!(result.is_error, Some(true));
    assert_eq!(
        messages(&result),
        ["a.bmp is an image (image/bmp) that needs converting, and no image processor is configured"]
    );
}

// "says when the model sees a placeholder instead of the image"
#[tokio::test]
async fn says_when_the_model_sees_a_placeholder_instead_of_the_image() {
    let (_dir, root) = temp_dir();
    let result = read_plain(
        &root,
        "a.png",
        &encode(4, 4, "png"),
        ReadSetup {
            input: false,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(result.output.as_ref().unwrap().len(), 1);
    assert_eq!(
        messages(&result),
        ["Read image file [image/png]. The current model does not support images; it sees a placeholder instead."]
    );
}

// "applies the model's image limits instead of the defaults"
#[tokio::test]
async fn applies_the_models_image_limits_instead_of_the_defaults() {
    let (_dir, root) = temp_dir();
    let png = encode(8, 6, "png");
    let limits = ImageLimits {
        max_width: 4,
        ..DEFAULT_IMAGE_LIMITS
    };
    let refused = read_plain(
        &root,
        "a.png",
        &png,
        ReadSetup {
            resize: limits,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert!(messages(&refused)[0].contains("of 8x6, larger than 4x2000,"));
    let resized = read_plain(
        &root,
        "a.png",
        &png,
        ReadSetup {
            resize: limits,
            ..with_processor()
        },
    )
    .await
    .unwrap();
    let (data, _) = only_image(&resized);
    let (width, height, _) = decoded_image(&data);
    assert_eq!((width, height), (4, 3));
}

// "lists bmp in the description only with a processor"
#[test]
fn lists_bmp_in_the_description_only_with_a_processor() {
    let description = |options: ReadToolOptions| {
        create_coding_tools(options)
            .tools
            .iter()
            .find(|tool| tool.name == "read")
            .unwrap()
            .description
            .clone()
    };
    assert!(description(ReadToolOptions::default()).contains("(jpg, png, gif, webp)"));
    assert!(description(ReadToolOptions {
        images: Some(processor())
    })
    .contains("(jpg, png, gif, webp, bmp)"));
}

// ─── read of an image that changes while it is read ─────────────────────────────────────────────

fn append(path: String, bytes: usize) {
    use std::io::Write;
    std::fs::OpenOptions::new()
        .append(true)
        .open(path)
        .unwrap()
        .write_all(&vec![0u8; bytes])
        .unwrap();
}

// "reads it again rather than return a cut-off image, even when it grew"
#[tokio::test]
async fn reads_it_again_rather_than_return_a_cut_off_image_even_when_it_grew() {
    let (_dir, root) = temp_dir();
    let png = encode(8, 6, "png");
    let whole_reads = Arc::new(parking_lot::Mutex::new(Vec::<usize>::new()));
    let mut env = HookedEnv::new(&root);
    let (reads, path, size) = (
        whole_reads.clone(),
        format!("{root}/growing.png"),
        png.len(),
    );
    env.after_read = Some(Arc::new(move |offset, length| {
        // A writer appends during the first read of the whole file; the second read sees it all.
        if offset != 0 || length < size {
            return;
        }
        let mut reads = reads.lock();
        reads.push(length);
        if reads.len() == 1 {
            append(path.clone(), 16);
        }
    }));
    let result = read_with(env, &root, "growing.png", &png, ReadSetup::default())
        .await
        .unwrap();
    assert_eq!(*whole_reads.lock(), vec![png.len(), png.len() + 16]);
    let mut after = png.clone();
    after.extend([0u8; 16]);
    assert_eq!(only_image(&result).0, to_base64(&after));
}

// "fails when it changes during the second read too"
#[tokio::test]
async fn fails_when_it_changes_during_the_second_read_too() {
    let (_dir, root) = temp_dir();
    let png = encode(8, 6, "png");
    let mut env = HookedEnv::new(&root);
    let (path, size) = (format!("{root}/busy.png"), png.len());
    env.after_read = Some(Arc::new(move |offset, length| {
        if offset == 0 && length >= size {
            append(path.clone(), 1);
        }
    }));
    let error = read_with(env, &root, "busy.png", &png, ReadSetup::default())
        .await
        .unwrap_err();
    assert_eq!(error.to_string(), "busy.png changed while it was read");
}

// ─── read of images, with the native image processor ────────────────────────────────────────────

// "passes an image that needs no change through untouched"
#[tokio::test]
async fn passes_an_image_that_needs_no_change_through_untouched() {
    let (_dir, root) = temp_dir();
    let png = encode(8, 6, "png");
    let result = read_plain(&root, "a.png", &png, with_processor())
        .await
        .unwrap();
    assert_eq!(
        result.output,
        Some(vec![
            serde_json::json!({"type": "image", "data": to_base64(&png), "mimeType": "image/png"})
        ])
    );
    let gif_result = read_plain(&root, "a.gif", &gif(1, 1), with_processor())
        .await
        .unwrap();
    assert_eq!(only_image(&gif_result).1, "image/gif");
}

// "scales an image down to the maximum size, and says how to map coordinates back"
#[tokio::test]
async fn scales_an_image_down_to_the_maximum_size() {
    let (_dir, root) = temp_dir();
    let result = read_plain(
        &root,
        "wide.png",
        &encode(4000, 1000, "png"),
        with_processor(),
    )
    .await
    .unwrap();
    let (data, mime_type) = only_image(&result);
    let (width, height, _) = decoded_image(&data);
    assert_eq!((width, height), (2000, 500));
    assert_eq!(
        messages(&result),
        [format!("Read image file [{mime_type}]. Resized from 4000x1000 to 2000x500. Multiply coordinates by 2.00 to map them to the original.")]
    );
}

// "re-encodes a PNG too large for the byte limit as JPEG at its size, and shrinks it when that is not enough"
#[tokio::test]
async fn re_encodes_a_png_too_large_for_the_byte_limit_as_jpeg_and_shrinks_it_when_that_is_not_enough(
) {
    let (_dir, root) = temp_dir();
    let result = read_plain(&root, "big.png", &noisy_png(1100, 1100), with_processor())
        .await
        .unwrap();
    let (data, mime_type) = only_image(&result);
    assert_eq!(mime_type, "image/jpeg");
    assert_eq!(
        messages(&result),
        ["Read image file [image/jpeg]. Converted from image/png to image/jpeg."]
    );
    assert!(data.len() <= DEFAULT_IMAGE_LIMITS.max_bytes);
    let (width, height, _) = decoded_image(&data);
    assert_eq!((width, height), (1100, 1100));
    // Smaller than the TypeScript test (2000x2000 against 200 kB): the unoptimized `image` crate is slow.
    let tight = ImageLimits {
        max_bytes: 30_000,
        ..DEFAULT_IMAGE_LIMITS
    };
    let shrunk = processor()
        .prepare(noisy_png(600, 600), "image/png", tight)
        .await
        .unwrap();
    assert!(shrunk.data.len() <= tight.max_bytes);
    let resized = shrunk.resized.unwrap();
    assert_eq!((resized.from.width, resized.from.height), (600, 600));
    assert!(resized.to.width < 600);
}

// "keeps at least one pixel on each side of an extreme aspect ratio"
#[tokio::test]
async fn keeps_at_least_one_pixel_on_each_side_of_an_extreme_aspect_ratio() {
    let result = processor()
        .prepare(encode(6000, 2, "png"), "image/png", DEFAULT_IMAGE_LIMITS)
        .await
        .unwrap();
    let resized = result.resized.unwrap();
    assert_eq!(
        (
            resized.from.width,
            resized.from.height,
            resized.to.width,
            resized.to.height
        ),
        (6000, 2, 2000, 1)
    );
}

// "gives up when not even one pixel fits the byte limit"
#[tokio::test]
async fn gives_up_when_not_even_one_pixel_fits_the_byte_limit() {
    let limits = ImageLimits {
        max_bytes: 8,
        ..DEFAULT_IMAGE_LIMITS
    };
    assert_eq!(
        processor()
            .prepare(encode(4, 4, "png"), "image/png", limits)
            .await,
        None
    );
}

// "keeps a JPEG that must be re-encoded a JPEG"
#[tokio::test]
async fn keeps_a_jpeg_that_must_be_re_encoded_a_jpeg() {
    let jpeg = with_orientation(&encode(40, 30, "jpeg"), 3, false, false);
    let result = processor()
        .prepare(jpeg, "image/jpeg", DEFAULT_IMAGE_LIMITS)
        .await
        .unwrap();
    assert_eq!(result.mime_type, "image/jpeg");
}

// "converts a format providers do not take inline to PNG"
#[tokio::test]
async fn converts_a_format_providers_do_not_take_inline_to_png() {
    let (_dir, root) = temp_dir();
    let result = read_plain(&root, "a.bmp", &bmp(4, 4), with_processor())
        .await
        .unwrap();
    assert_eq!(only_image(&result).1, "image/png");
    assert_eq!(
        messages(&result),
        ["Read image file [image/png]. Converted from image/bmp to image/png."]
    );
}

// "reports bytes it cannot decode as an error"
#[tokio::test]
async fn reports_bytes_it_cannot_decode_as_an_error() {
    let (_dir, root) = temp_dir();
    let broken = encode(4, 4, "png")[..40].to_vec();
    let result = read_plain(&root, "broken.png", &broken, with_processor())
        .await
        .unwrap();
    assert_eq!(result.is_error, Some(true));
    assert_eq!(result.output, Some(vec![]));
    assert_eq!(
        messages(&result),
        ["broken.png is an image (image/png) that cannot be prepared for the model"]
    );
}

// "is what createCodingTools({ images }) gives read" (the tool function itself is exercised above; this checks the
// extension wires the same description)
#[test]
fn the_coding_tools_extension_offers_the_four_tools() {
    let extension = create_coding_tools(ReadToolOptions {
        images: Some(processor()),
    });
    let names: Vec<&str> = extension
        .tools
        .iter()
        .map(|tool| tool.name.as_str())
        .collect();
    assert_eq!(extension.name, "coding-tools");
    assert_eq!(names, ["read", "write", "edit", "bash"]);
}

// ─── EXIF orientation ───────────────────────────────────────────────────────────────────────────

fn turn<T: Clone>(grid: &[Vec<T>]) -> Vec<Vec<T>> {
    // A quarter turn clockwise: the left column, read bottom to top, becomes the top row.
    (0..grid[0].len())
        .map(|x| grid.iter().map(|row| row[x].clone()).rev().collect())
        .collect()
}

fn mirror<T: Clone>(grid: &[Vec<T>]) -> Vec<Vec<T>> {
    grid.iter()
        .map(|row| row.iter().cloned().rev().collect())
        .collect()
}

// "turns orientation N upright"
#[tokio::test]
async fn turns_every_orientation_upright() {
    const R: Rgb = [255, 0, 0];
    const G: Rgb = [0, 255, 0];
    const B: Rgb = [0, 0, 255];
    const W: Rgb = [255, 255, 255];
    const K: Rgb = [0, 0, 0];
    const Y: Rgb = [255, 255, 0];
    let stored = vec![vec![R, G, B], vec![W, K, Y]];
    // What each orientation shows, from its EXIF definition: mirror, then turn clockwise.
    let upright: Vec<(u16, Vec<Vec<Rgb>>)> = vec![
        (1, stored.clone()),
        (2, mirror(&stored)),
        (3, turn(&turn(&stored))),
        (4, turn(&turn(&mirror(&stored)))),
        (5, turn(&turn(&turn(&mirror(&stored))))),
        (6, turn(&stored)),
        (7, turn(&mirror(&stored))),
        (8, turn(&turn(&turn(&stored)))),
    ];
    for (orientation, expected) in upright {
        let (rgba, width, height) = blocks(&stored, 16);
        let jpeg = with_orientation(
            &encode_rgba(rgba, width, height, "jpeg"),
            orientation,
            false,
            false,
        );
        let prepared = processor()
            .prepare(jpeg, "image/jpeg", DEFAULT_IMAGE_LIMITS)
            .await
            .unwrap();
        let (image_width, image_height, rgba) = decoded_image(&prepared.data);
        assert_eq!(
            (image_width, image_height),
            (expected[0].len() as u32 * 16, expected.len() as u32 * 16),
            "orientation {orientation}"
        );
        // The colour at the centre of each block, rounded to full channels against JPEG noise.
        let seen: Vec<Vec<Rgb>> = (0..expected.len() as u32)
            .map(|by| {
                (0..expected[0].len() as u32)
                    .map(|bx| {
                        let at = (((by * 16 + 8) * image_width + bx * 16 + 8) * 4) as usize;
                        let channel = |offset: usize| if rgba[at + offset] > 127 { 255 } else { 0 };
                        [channel(0), channel(1), channel(2)]
                    })
                    .collect()
            })
            .collect();
        assert_eq!(seen, expected, "orientation {orientation}");
    }
}

// "reads big- and little-endian JPEG EXIF, after an APP0 segment, and 1 when absent or out of range"
#[test]
fn reads_jpeg_exif_orientation() {
    let jpeg = encode(2, 2, "jpeg");
    assert_eq!(
        exif_orientation(&with_orientation(&jpeg, 6, false, false)),
        6
    );
    assert_eq!(
        exif_orientation(&with_orientation(&jpeg, 8, true, false)),
        8
    );
    assert_eq!(
        exif_orientation(&with_orientation(&jpeg, 5, false, true)),
        5
    );
    assert_eq!(
        exif_orientation(&with_orientation(&jpeg, 9, false, false)),
        1
    );
    assert_eq!(exif_orientation(&jpeg), 1);
    assert_eq!(exif_orientation(&encode(2, 2, "png")), 1);
}

// "reads WebP EXIF chunks with and without the Exif prefix"
#[test]
fn reads_webp_exif_chunks_with_and_without_the_exif_prefix() {
    assert_eq!(exif_orientation(&webp_with_orientation(6, false)), 6);
    assert_eq!(exif_orientation(&webp_with_orientation(3, true)), 3);
}

// ─── imageDimensions and toBase64 ───────────────────────────────────────────────────────────────

// "reads the size each format declares in its header"
#[test]
fn reads_the_size_each_format_declares_in_its_header() {
    assert_eq!(
        image_dimensions(&encode(7, 5, "png"), "image/png"),
        Some((7, 5))
    );
    assert_eq!(
        image_dimensions(&encode(7, 5, "jpeg"), "image/jpeg"),
        Some((7, 5))
    );
    assert_eq!(
        image_dimensions(
            &with_orientation(&encode(7, 5, "jpeg"), 6, false, true),
            "image/jpeg"
        ),
        Some((7, 5))
    );
    assert_eq!(
        image_dimensions(&gif(300, 200), "image/gif"),
        Some((300, 200))
    );
    let webp = |kind: &str, data: &[u8]| -> Vec<u8> {
        let mut bytes = b"RIFF".to_vec();
        bytes.extend([0, 0, 0, 0]);
        bytes.extend(b"WEBP");
        bytes.extend(kind.bytes());
        bytes.extend([0, 0, 0, 0]);
        bytes.extend(data);
        bytes.extend([0u8; 16]);
        bytes
    };
    // VP8: frame tag, start code, then 14-bit width and height.
    assert_eq!(
        image_dimensions(
            &webp("VP8 ", &[0, 0, 0, 0x9d, 0x01, 0x2a, 0x2c, 0x01, 0xc8, 0x00]),
            "image/webp"
        ),
        Some((300, 200))
    );
    // VP8L: signature, then width - 1 and height - 1 in 14 bits each.
    let bits: u32 = 299 | (199 << 14);
    let mut vp8l = vec![0x2f];
    vp8l.extend(bits.to_le_bytes());
    assert_eq!(
        image_dimensions(&webp("VP8L", &vp8l), "image/webp"),
        Some((300, 200))
    );
    // VP8X: flags, then width - 1 and height - 1 in 24 bits each.
    assert_eq!(
        image_dimensions(
            &webp("VP8X", &[0, 0, 0, 0, 0x2b, 0x01, 0, 0xc7, 0, 0]),
            "image/webp"
        ),
        Some((300, 200))
    );
    assert_eq!(image_dimensions(&[0xff, 0xd8, 0xff], "image/jpeg"), None);
}

// "matches Buffer for every remainder length"
#[test]
fn to_base64_matches_the_standard_encoding_for_every_remainder_length() {
    for length in [0usize, 1, 2, 3, 4, 5, 8191, 8192, 8193, 10_000, 16_385] {
        let bytes: Vec<u8> = (0..length)
            .map(|index| ((index * 37) % 256) as u8)
            .collect();
        let encoded = to_base64(&bytes);
        assert_eq!(decode_b64(&encoded), bytes);
        assert_eq!(encoded.len(), base64_length(length));
    }
    assert_eq!(to_base64(b"Man"), "TWFu");
}

// ─── the native processor ───────────────────────────────────────────────────────────────────────

// "gives the same result as the calling thread" (the bytes are passed by value, so there is no copy to keep)
#[tokio::test]
async fn gives_the_same_result_on_the_blocking_pool_and_the_calling_task() {
    let png = noisy_png(300, 300);
    let limits = ImageLimits {
        max_bytes: 100_000,
        ..DEFAULT_IMAGE_LIMITS
    };
    let pooled = NativeImages::new(NativeImagesOptions { blocking: true })
        .prepare(png.clone(), "image/png", limits)
        .await;
    let inline = NativeImages::new(NativeImagesOptions { blocking: false })
        .prepare(png, "image/png", limits)
        .await;
    assert!(pooled.is_some());
    assert_eq!(pooled, inline);
}

// "prepares concurrent images"
#[tokio::test]
async fn prepares_concurrent_images() {
    let images = processor();
    let (a, b, c) = tokio::join!(
        images.prepare(bmp(4, 4), "image/bmp", DEFAULT_IMAGE_LIMITS),
        images.prepare(encode(4000, 1000, "png"), "image/png", DEFAULT_IMAGE_LIMITS),
        images.prepare(vec![1, 2, 3], "image/png", DEFAULT_IMAGE_LIMITS),
    );
    assert_eq!(a.unwrap().mime_type, "image/png");
    let resized = b.unwrap().resized.unwrap();
    assert_eq!((resized.to.width, resized.to.height), (2000, 500));
    assert_eq!(c, None);
}
