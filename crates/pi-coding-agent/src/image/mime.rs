//! Image MIME sniffing — port of `packages/coding-agent/src/utils/mime.ts`.
//!
//! Only the magic bytes decide; the file extension is ignored. The refusals
//! are upstream's too: a JPEG whose fourth byte is `0xf7` (JPEG-LS), an APNG
//! (an `acTL` chunk before the first `IDAT`), and a BMP whose header does not
//! describe a single-plane image of a supported depth.

use std::io::Read;
use std::path::Path;

/// How many leading bytes [`detect_supported_image_mime_type_from_file`]
/// reads (upstream `IMAGE_TYPE_SNIFF_BYTES`).
pub const IMAGE_TYPE_SNIFF_BYTES: usize = 4100;

const PNG_SIGNATURE: [u8; 8] = [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a];

/// Sniff `bytes` for a supported image format (upstream
/// `detectSupportedImageMimeType`).
pub fn detect_supported_image_mime_type(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        return (bytes.get(3) != Some(&0xf7)).then_some("image/jpeg");
    }
    if bytes.starts_with(&PNG_SIGNATURE) {
        return (is_png(bytes) && !is_animated_png(bytes)).then_some("image/png");
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return Some("image/gif");
    }
    if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP".as_slice()) {
        return Some("image/webp");
    }
    if bytes.starts_with(b"BM") && is_bmp(bytes) {
        return Some("image/bmp");
    }
    None
}

/// Sniff the first [`IMAGE_TYPE_SNIFF_BYTES`] of the file at `path`
/// (upstream `detectSupportedImageMimeTypeFromFile`). The rest of the file is
/// never read.
pub fn detect_supported_image_mime_type_from_file(
    path: &Path,
) -> std::io::Result<Option<&'static str>> {
    let file = std::fs::File::open(path)?;
    let mut head = Vec::with_capacity(IMAGE_TYPE_SNIFF_BYTES);
    file.take(IMAGE_TYPE_SNIFF_BYTES as u64)
        .read_to_end(&mut head)?;
    Ok(detect_supported_image_mime_type(&head))
}

/// A PNG whose first chunk is an `IHDR` of the expected length.
fn is_png(bytes: &[u8]) -> bool {
    bytes.len() >= 16
        && read_u32_be(bytes, PNG_SIGNATURE.len()) == 13
        && bytes.get(12..16) == Some(b"IHDR".as_slice())
}

/// True for an APNG (an `acTL` chunk before the first `IDAT`).
fn is_animated_png(bytes: &[u8]) -> bool {
    let mut offset = PNG_SIGNATURE.len();
    while offset + 8 <= bytes.len() {
        let chunk_length = read_u32_be(bytes, offset) as usize;
        let chunk_type = bytes.get(offset + 4..offset + 8).unwrap_or_default();
        if chunk_type == b"acTL" {
            return true;
        }
        if chunk_type == b"IDAT" {
            return false;
        }
        let Some(next) = offset
            .checked_add(8)
            .and_then(|next| next.checked_add(chunk_length))
            .and_then(|next| next.checked_add(4))
        else {
            return false;
        };
        if next <= offset || next > bytes.len() {
            return false;
        }
        offset = next;
    }
    false
}

/// A BMP with a plausible header: single colour plane and a supported depth.
fn is_bmp(bytes: &[u8]) -> bool {
    if bytes.len() < 26 {
        return false;
    }
    let declared_file_size = read_u32_le(bytes, 2);
    let pixel_data_offset = read_u32_le(bytes, 10);
    let dib_header_size = read_u32_le(bytes, 14);
    if declared_file_size != 0 && declared_file_size < 26 {
        return false;
    }
    if u64::from(pixel_data_offset) < 14 + u64::from(dib_header_size) {
        return false;
    }
    if declared_file_size != 0 && pixel_data_offset >= declared_file_size {
        return false;
    }

    let (color_planes, bits_per_pixel) = if dib_header_size == 12 {
        (read_u16_le(bytes, 22), read_u16_le(bytes, 24))
    } else if (40..=124).contains(&dib_header_size) {
        if bytes.len() < 30 {
            return false;
        }
        (read_u16_le(bytes, 26), read_u16_le(bytes, 28))
    } else {
        return false;
    };

    color_planes == 1 && matches!(bits_per_pixel, 1 | 4 | 8 | 16 | 24 | 32)
}

fn byte(bytes: &[u8], offset: usize) -> u32 {
    u32::from(bytes.get(offset).copied().unwrap_or(0))
}

fn read_u16_le(bytes: &[u8], offset: usize) -> u32 {
    byte(bytes, offset) | (byte(bytes, offset + 1) << 8)
}

fn read_u32_be(bytes: &[u8], offset: usize) -> u32 {
    (byte(bytes, offset) << 24)
        | (byte(bytes, offset + 1) << 16)
        | (byte(bytes, offset + 2) << 8)
        | byte(bytes, offset + 3)
}

fn read_u32_le(bytes: &[u8], offset: usize) -> u32 {
    byte(bytes, offset)
        | (byte(bytes, offset + 1) << 8)
        | (byte(bytes, offset + 2) << 16)
        | (byte(bytes, offset + 3) << 24)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gif_needs_a_full_version_signature() {
        assert_eq!(
            detect_supported_image_mime_type(b"GIF89a\x01\x00"),
            Some("image/gif")
        );
        assert_eq!(
            detect_supported_image_mime_type(b"GIF87a\x01\x00"),
            Some("image/gif")
        );
        assert_eq!(detect_supported_image_mime_type(b"GIF is a word"), None);
    }

    #[test]
    fn jpeg_ls_is_refused() {
        assert_eq!(
            detect_supported_image_mime_type(&[0xff, 0xd8, 0xff, 0xe0]),
            Some("image/jpeg")
        );
        assert_eq!(
            detect_supported_image_mime_type(&[0xff, 0xd8, 0xff, 0xf7]),
            None
        );
    }
}
