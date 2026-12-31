//! EXIF orientation — port of `packages/coding-agent/src/utils/exif-orientation.ts`.
//!
//! The orientation tag (`0x0112`) is read straight out of the first IFD of a
//! JPEG `APP1 Exif` segment or a WebP `EXIF` chunk, like upstream; there is
//! no general EXIF parser behind it. Anything malformed reads as `1` (no
//! transform).

use ::image::DynamicImage;

/// The EXIF orientation of a JPEG or WebP, `1` when absent or invalid
/// (upstream `getExifOrientation`).
pub fn exif_orientation(bytes: &[u8]) -> u8 {
    let tiff_offset = if bytes.len() >= 2 && bytes[0] == 0xff && bytes[1] == 0xd8 {
        find_jpeg_tiff_offset(bytes)
    } else if bytes.len() >= 12 && bytes.starts_with(b"RIFF") && &bytes[8..12] == b"WEBP" {
        find_webp_tiff_offset(bytes)
    } else {
        None
    };
    tiff_offset.map_or(1, |offset| read_orientation_from_tiff(bytes, offset))
}

/// True when `orientation` swaps width and height (the 90° / 270° cases).
pub fn swaps_dimensions(orientation: u8) -> bool {
    matches!(orientation, 5..=8)
}

/// Rotate / flip `image` per the EXIF orientation found in `original_bytes`
/// (upstream `applyExifOrientation`).
pub fn apply_exif_orientation(image: DynamicImage, original_bytes: &[u8]) -> DynamicImage {
    apply_orientation(image, exif_orientation(original_bytes))
}

/// Apply an already-read orientation value.
pub fn apply_orientation(image: DynamicImage, orientation: u8) -> DynamicImage {
    match orientation {
        2 => image.fliph(),
        3 => image.rotate180(),
        4 => image.flipv(),
        // Upstream: rotate 90° clockwise, then flip horizontally.
        5 => image.rotate90().fliph(),
        6 => image.rotate90(),
        // Upstream: rotate 90° counter-clockwise, then flip horizontally.
        7 => image.rotate270().fliph(),
        8 => image.rotate270(),
        _ => image,
    }
}

fn read_orientation_from_tiff(bytes: &[u8], tiff_start: usize) -> u8 {
    if tiff_start + 8 > bytes.len() {
        return 1;
    }
    let little_endian = bytes[tiff_start] == 0x49 && bytes[tiff_start + 1] == 0x49;
    let read16 = |pos: usize| -> Option<u32> {
        let pair = bytes.get(pos..pos + 2)?;
        Some(if little_endian {
            u32::from(u16::from_le_bytes([pair[0], pair[1]]))
        } else {
            u32::from(u16::from_be_bytes([pair[0], pair[1]]))
        })
    };
    let read32 = |pos: usize| -> Option<u32> {
        let quad: [u8; 4] = bytes.get(pos..pos + 4)?.try_into().ok()?;
        Some(if little_endian {
            u32::from_le_bytes(quad)
        } else {
            u32::from_be_bytes(quad)
        })
    };

    let Some(ifd_offset) = read32(tiff_start + 4) else {
        return 1;
    };
    let Some(ifd_start) = tiff_start.checked_add(ifd_offset as usize) else {
        return 1;
    };
    if ifd_start + 2 > bytes.len() {
        return 1;
    }
    let Some(entry_count) = read16(ifd_start) else {
        return 1;
    };
    for index in 0..entry_count as usize {
        let entry_pos = ifd_start + 2 + index * 12;
        if entry_pos + 12 > bytes.len() {
            return 1;
        }
        if read16(entry_pos) == Some(0x0112) {
            return match read16(entry_pos + 8) {
                Some(value @ 1..=8) => value as u8,
                _ => 1,
            };
        }
    }
    1
}

fn find_jpeg_tiff_offset(bytes: &[u8]) -> Option<usize> {
    let mut offset = 2usize;
    while offset + 1 < bytes.len() {
        if bytes[offset] != 0xff {
            return None;
        }
        let marker = bytes[offset + 1];
        if marker == 0xff {
            offset += 1;
            continue;
        }
        if marker == 0xe1 {
            if offset + 4 >= bytes.len() {
                return None;
            }
            let segment_start = offset + 4;
            if segment_start + 6 > bytes.len() {
                return None;
            }
            if has_exif_header(bytes, segment_start) {
                return Some(segment_start + 6);
            }
        }
        if offset + 4 > bytes.len() {
            return None;
        }
        let length = (usize::from(bytes[offset + 2]) << 8) | usize::from(bytes[offset + 3]);
        offset += 2 + length;
    }
    None
}

fn find_webp_tiff_offset(bytes: &[u8]) -> Option<usize> {
    let mut offset = 12usize;
    while offset + 8 <= bytes.len() {
        let chunk_id = &bytes[offset..offset + 4];
        let chunk_size = u32::from_le_bytes([
            bytes[offset + 4],
            bytes[offset + 5],
            bytes[offset + 6],
            bytes[offset + 7],
        ]) as usize;
        let data_start = offset + 8;
        if chunk_id == b"EXIF" {
            if data_start.checked_add(chunk_size)? > bytes.len() {
                return None;
            }
            // Some WebP files put an "Exif\0\0" prefix before the TIFF header.
            return Some(if chunk_size >= 6 && has_exif_header(bytes, data_start) {
                data_start + 6
            } else {
                data_start
            });
        }
        // RIFF chunks are padded to an even size.
        offset = data_start
            .checked_add(chunk_size)?
            .checked_add(chunk_size % 2)?;
    }
    None
}

fn has_exif_header(bytes: &[u8], offset: usize) -> bool {
    bytes.get(offset..offset + 6) == Some(b"Exif\0\0".as_slice())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A minimal JPEG prefix: SOI + APP1 Exif with one big-endian IFD entry.
    fn jpeg_with_orientation(orientation: u16) -> Vec<u8> {
        let mut tiff = vec![b'M', b'M', 0, 42, 0, 0, 0, 8, 0, 1];
        tiff.extend_from_slice(&[0x01, 0x12, 0, 3, 0, 0, 0, 1]);
        tiff.extend_from_slice(&orientation.to_be_bytes());
        tiff.extend_from_slice(&[0, 0, 0, 0, 0, 0]);
        let mut segment = b"Exif\0\0".to_vec();
        segment.extend_from_slice(&tiff);
        let length = (segment.len() + 2) as u16;
        let mut bytes = vec![0xff, 0xd8, 0xff, 0xe1];
        bytes.extend_from_slice(&length.to_be_bytes());
        bytes.extend_from_slice(&segment);
        bytes
    }

    #[test]
    fn reads_jpeg_orientation() {
        assert_eq!(exif_orientation(&jpeg_with_orientation(6)), 6);
        assert_eq!(exif_orientation(&jpeg_with_orientation(9)), 1);
        assert_eq!(exif_orientation(&[0xff, 0xd8]), 1);
    }
}
