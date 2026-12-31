//! `/arminsayshi` and `/dementedelves` transcript blocks.
//!
//! Ports of upstream's `ArminComponent` (`components/armin.ts`) and
//! `EarendilAnnouncementComponent` (`components/earendil-announcement.ts`).
//!
//! Deviations, both narrowing: Armin is shown as the finished half-block
//! image without upstream's random reveal animation or the fullscreen 3D
//! variant (`easter-egg-3d.ts`), and the announcement omits the bundled
//! `clankolas.png` (no image asset ships with this port).

use crate::components::message::{MessageItem, MessageView};
use crate::theme::ThemeColor;
use crate::utils::styled::{SpanStyle, StyledLine, StyledSpan};

/// XBM image: 31x36 pixels, LSB first, 1 = background, 0 = foreground.
pub const ARMIN_WIDTH: usize = 31;
/// Image height in pixels.
pub const ARMIN_HEIGHT: usize = 36;
const BYTES_PER_ROW: usize = ARMIN_WIDTH.div_ceil(8);

#[rustfmt::skip]
const BITS: [u8; 144] = [
    0xff, 0xff, 0xff, 0x7f, 0xff, 0xf0, 0xff, 0x7f, 0xff, 0xed, 0xff, 0x7f, 0xff, 0xdb, 0xff, 0x7f, 0xff, 0xb7, 0xff,
    0x7f, 0xff, 0x77, 0xfe, 0x7f, 0x3f, 0xf8, 0xfe, 0x7f, 0xdf, 0xff, 0xfe, 0x7f, 0xdf, 0x3f, 0xfc, 0x7f, 0x9f, 0xc3,
    0xfb, 0x7f, 0x6f, 0xfc, 0xf4, 0x7f, 0xf7, 0x0f, 0xf7, 0x7f, 0xf7, 0xff, 0xf7, 0x7f, 0xf7, 0xff, 0xe3, 0x7f, 0xf7,
    0x07, 0xe8, 0x7f, 0xef, 0xf8, 0x67, 0x70, 0x0f, 0xff, 0xbb, 0x6f, 0xf1, 0x00, 0xd0, 0x5b, 0xfd, 0x3f, 0xec, 0x53,
    0xc1, 0xff, 0xef, 0x57, 0x9f, 0xfd, 0xee, 0x5f, 0x9f, 0xfc, 0xae, 0x5f, 0x1f, 0x78, 0xac, 0x5f, 0x3f, 0x00, 0x50,
    0x6c, 0x7f, 0x00, 0xdc, 0x77, 0xff, 0xc0, 0x3f, 0x78, 0xff, 0x01, 0xf8, 0x7f, 0xff, 0x03, 0x9c, 0x78, 0xff, 0x07,
    0x8c, 0x7c, 0xff, 0x0f, 0xce, 0x78, 0xff, 0xff, 0xcf, 0x7f, 0xff, 0xff, 0xcf, 0x78, 0xff, 0xff, 0xdf, 0x78, 0xff,
    0xff, 0xdf, 0x7d, 0xff, 0xff, 0x3f, 0x7e, 0xff, 0xff, 0xff, 0x7f,
];

const BLOG_URL: &str = "https://mariozechner.at/posts/2026-04-08-ive-sold-out/";

/// Whether the pixel at `(x, y)` is foreground.
pub fn is_armin_pixel(x: usize, y: usize) -> bool {
    if y >= ARMIN_HEIGHT || x >= ARMIN_WIDTH {
        return false;
    }
    let byte = BITS.get(y * BYTES_PER_ROW + x / 8).copied().unwrap_or(0xff);
    (byte >> (x % 8)) & 1 == 0
}

/// The finished image as half-block rows (two pixel rows per text row).
pub fn armin_rows() -> Vec<String> {
    (0..ARMIN_HEIGHT.div_ceil(2))
        .map(|row| {
            (0..ARMIN_WIDTH)
                .map(
                    |x| match (is_armin_pixel(x, row * 2), is_armin_pixel(x, row * 2 + 1)) {
                        (true, true) => '█',
                        (true, false) => '▀',
                        (false, true) => '▄',
                        (false, false) => ' ',
                    },
                )
                .collect()
        })
        .collect()
}

fn armin_lines() -> Vec<StyledLine> {
    let accent = SpanStyle::fg(ThemeColor::Accent);
    let mut lines: Vec<StyledLine> = armin_rows()
        .into_iter()
        .map(|row| vec![StyledSpan::new(format!(" {row}"), accent)])
        .collect();
    lines.push(vec![StyledSpan::new(" ARMIN SAYS HI".to_string(), accent)]);
    lines
}

fn announcement_lines(width: u16) -> Vec<StyledLine> {
    let border = || -> StyledLine {
        vec![StyledSpan::new(
            "─".repeat(width.max(1) as usize),
            SpanStyle::fg(ThemeColor::Accent),
        )]
    };
    vec![
        border(),
        vec![StyledSpan::new(
            " pi has joined Earendil".to_string(),
            SpanStyle::fg(ThemeColor::Accent).bold(),
        )],
        Vec::new(),
        vec![StyledSpan::new(
            " Read the blog post:".to_string(),
            SpanStyle::fg(ThemeColor::Muted),
        )],
        vec![StyledSpan::new(
            format!(" {BLOG_URL}"),
            SpanStyle::fg(ThemeColor::MdLink),
        )],
        Vec::new(),
        border(),
    ]
}

impl MessageView {
    /// `/arminsayshi`: a spacer row, then the Armin image.
    pub fn push_armin(&mut self) {
        self.push_notice(vec![Vec::new()]);
        self.push(MessageItem::notice(armin_lines()));
    }

    /// `/dementedelves`: a spacer row, then the Earendil announcement.
    pub fn push_earendil_announcement(&mut self, width: u16) {
        self.push_notice(vec![Vec::new()]);
        self.push(MessageItem::notice(announcement_lines(width)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn armin_has_eighteen_rows_of_thirty_one_cells() {
        let rows = armin_rows();
        assert_eq!(rows.len(), 18);
        assert!(rows.iter().all(|row| row.chars().count() == ARMIN_WIDTH));
        assert!(rows.iter().any(|row| row.contains('█')));
    }
}
