//! Colour parsing and Oklab / OKLCH / OKHSL conversion.
//!
//! Port of `packages/tui/src/colors.ts` (`parseColor`, OKLCH gamut mapping)
//! and `packages/tui/src/oklab.ts` (Björn Ottosson's OKHSL reference
//! implementation, MIT licensed, Copyright (c) 2021 Björn Ottosson).
//!
//! Theme documents (v1.3.0 built-ins and modern custom themes) write colours
//! as `#RGB`, `#RRGGBB`, `oklch(L C H)` or `okhsl(H S L)`. Every functional
//! form is converted to an sRGB triple here, so the rest of the theme code
//! only ever deals with `#rrggbb` literals, palette indices and the terminal
//! default.

/// An sRGB triple (8 bits per channel).
pub type Rgb = (u8, u8, u8);

type Vector = [f64; 3];
type Matrix = [Vector; 3];

fn multiply(m: &Matrix, v: Vector) -> Vector {
    [
        m[0][0] * v[0] + m[0][1] * v[1] + m[0][2] * v[2],
        m[1][0] * v[0] + m[1][1] * v[1] + m[1][2] * v[2],
        m[2][0] * v[0] + m[2][1] * v[1] + m[2][2] * v[2],
    ]
}

const LINEAR_SRGB_TO_LMS: Matrix = [
    [0.4122214694707629, 0.5363325372617349, 0.0514459932675022],
    [0.2119034958178251, 0.6806995506452344, 0.1073969535369405],
    [0.0883024591900564, 0.2817188391361215, 0.6299787016738222],
];
const LMS_TO_LAB: Matrix = [
    [0.210454268309314, 0.793617774702305, -0.0040720430116193],
    [1.9779985324311684, -2.42859224204858, 0.450593709617411],
    [0.0259040424655478, 0.7827717124575296, -0.8086757549230774],
];
const LAB_TO_LMS: Matrix = [
    [1.0, 0.3963377773761749, 0.2158037573099136],
    [1.0, -0.1055613458156586, -0.0638541728258133],
    [1.0, -0.0894841775298119, -1.2914855480194092],
];
const LMS_TO_LINEAR_SRGB: Matrix = [
    [4.0767416360759583, -3.3077115392580629, 0.2309699031821043],
    [-1.2684379732850315, 2.6097573492876882, -0.341319376002657],
    [-0.0041960761386756, -0.7034186179359362, 1.7076146940746117],
];

/// Per sRGB channel: the (a, b) half-plane where that channel clips first,
/// and the polynomial approximating the maximum saturation there.
const SATURATION_FIT: [([f64; 2], [f64; 5]); 3] = [
    (
        [-1.8817031, -0.80936501],
        [1.19086277, 1.76576728, 0.59662641, 0.75515197, 0.56771245],
    ),
    (
        [1.8144408, -1.19445267],
        [0.73956515, -0.45954404, 0.08285427, 0.12541073, -0.14503204],
    ),
    (
        [0.13110758, 1.81333971],
        [1.35733652, -0.00915799, -1.1513021, -0.50559606, 0.00692167],
    ),
];

const K1: f64 = 0.206;
const K2: f64 = 0.03;
const K3: f64 = (1.0 + K1) / (1.0 + K2);

/// Oklab lightness to OKHSL lightness.
pub fn oklab_to_okhsl_lightness(x: f64) -> f64 {
    0.5 * (K3 * x - K1 + ((K3 * x - K1).powi(2) + 4.0 * K2 * K3 * x).sqrt())
}

/// OKHSL lightness to Oklab lightness.
pub fn okhsl_to_oklab_lightness(x: f64) -> f64 {
    (x * x + K1 * x) / (K3 * (x + K2))
}

fn linear_to_srgb(value: f64) -> f64 {
    if value > 0.0031308 {
        1.055 * value.powf(1.0 / 2.4) - 0.055
    } else {
        12.92 * value
    }
}

fn srgb_to_linear(value: f64) -> f64 {
    if value <= 0.04045 {
        value / 12.92
    } else {
        ((value + 0.055) / 1.055).powf(2.4)
    }
}

/// Oklab `[L, a, b]` to linear sRGB (0-1, may leave the gamut).
pub fn oklab_to_linear_srgb(lab: Vector) -> Vector {
    let lms = multiply(&LAB_TO_LMS, lab);
    multiply(
        &LMS_TO_LINEAR_SRGB,
        [lms[0].powi(3), lms[1].powi(3), lms[2].powi(3)],
    )
}

fn linear_srgb_to_oklab(rgb: Vector) -> Vector {
    let lms = multiply(&LINEAR_SRGB_TO_LMS, rgb);
    multiply(&LMS_TO_LAB, [lms[0].cbrt(), lms[1].cbrt(), lms[2].cbrt()])
}

/// sRGB channels to Oklab `[L, a, b]`.
pub fn rgb_to_oklab(rgb: Rgb) -> Vector {
    linear_srgb_to_oklab([
        srgb_to_linear(rgb.0 as f64 / 255.0),
        srgb_to_linear(rgb.1 as f64 / 255.0),
        srgb_to_linear(rgb.2 as f64 / 255.0),
    ])
}

/// Linear sRGB to rounded sRGB channels, clipping out-of-gamut channels.
pub fn linear_srgb_to_rgb(linear: Vector) -> Rgb {
    let channel = |value: f64| (linear_to_srgb(value).clamp(0.0, 1.0) * 255.0).round() as u8;
    (channel(linear[0]), channel(linear[1]), channel(linear[2]))
}

fn lms_slopes(a: f64, b: f64) -> Vector {
    [
        LAB_TO_LMS[0][1] * a + LAB_TO_LMS[0][2] * b,
        LAB_TO_LMS[1][1] * a + LAB_TO_LMS[1][2] * b,
        LAB_TO_LMS[2][1] * a + LAB_TO_LMS[2][2] * b,
    ]
}

fn dot(row: &Vector, values: &Vector) -> f64 {
    row[0] * values[0] + row[1] * values[1] + row[2] * values[2]
}

fn max_saturation(a: f64, b: f64) -> f64 {
    let channel = SATURATION_FIT
        .iter()
        .enumerate()
        .position(|(index, ([x, y], _))| index == 2 || x * a + y * b > 1.0)
        .unwrap_or(2);
    let [k0, k1, k2, k3, k4] = SATURATION_FIT[channel].1;
    let weights = &LMS_TO_LINEAR_SRGB[channel];
    let saturation = k0 + k1 * a + k2 * b + k3 * a * a + k4 * a * b;

    let slopes = lms_slopes(a, b);
    let base = [
        1.0 + saturation * slopes[0],
        1.0 + saturation * slopes[1],
        1.0 + saturation * slopes[2],
    ];
    let f = dot(
        weights,
        &[base[0].powi(3), base[1].powi(3), base[2].powi(3)],
    );
    let f1 = dot(
        weights,
        &[
            3.0 * slopes[0] * base[0].powi(2),
            3.0 * slopes[1] * base[1].powi(2),
            3.0 * slopes[2] * base[2].powi(2),
        ],
    );
    let f2 = dot(
        weights,
        &[
            6.0 * slopes[0].powi(2) * base[0],
            6.0 * slopes[1].powi(2) * base[1],
            6.0 * slopes[2].powi(2) * base[2],
        ],
    );
    saturation - (f * f1) / (f1 * f1 - 0.5 * f * f2)
}

fn cusp(a: f64, b: f64) -> (f64, f64) {
    let saturation = max_saturation(a, b);
    let rgb = oklab_to_linear_srgb([1.0, saturation * a, saturation * b]);
    let lightness = (1.0 / rgb[0].max(rgb[1]).max(rgb[2])).cbrt();
    (lightness, lightness * saturation)
}

fn max_chroma(a: f64, b: f64, lightness: f64, (cusp_l, cusp_c): (f64, f64)) -> f64 {
    if lightness <= cusp_l {
        return (cusp_c * lightness) / cusp_l;
    }
    let t = (cusp_c * (lightness - 1.0)) / (cusp_l - 1.0);
    let slopes = lms_slopes(a, b);
    let lms = [
        lightness + t * slopes[0],
        lightness + t * slopes[1],
        lightness + t * slopes[2],
    ];
    let cubes = [lms[0].powi(3), lms[1].powi(3), lms[2].powi(3)];
    let first = [
        3.0 * slopes[0] * lms[0].powi(2),
        3.0 * slopes[1] * lms[1].powi(2),
        3.0 * slopes[2] * lms[2].powi(2),
    ];
    let second = [
        6.0 * slopes[0].powi(2) * lms[0],
        6.0 * slopes[1].powi(2) * lms[1],
        6.0 * slopes[2].powi(2) * lms[2],
    ];
    let step = LMS_TO_LINEAR_SRGB
        .iter()
        .map(|row| {
            let f = dot(row, &cubes) - 1.0;
            let f1 = dot(row, &first);
            let f2 = dot(row, &second);
            let u = f1 / (f1 * f1 - 0.5 * f * f2);
            if u >= 0.0 {
                -f * u
            } else {
                f64::MAX
            }
        })
        .fold(f64::MAX, f64::min);
    t + step
}

fn chroma_stops(l: f64, a: f64, b: f64) -> (f64, f64, f64) {
    let peak = cusp(a, b);
    let c_max = max_chroma(a, b, l, peak);
    let k = c_max / (l * (peak.1 / peak.0)).min((1.0 - l) * (peak.1 / (1.0 - peak.0)));
    let mid_s = 0.11516993
        + 1.0
            / (7.4477897
                + 4.1590124 * b
                + a * (-2.19557347
                    + 1.75198401 * b
                    + a * (-2.13704948 - 10.02301043 * b
                        + a * (-4.24894561 + 5.38770819 * b + 4.69891013 * a))));
    let mid_t = 0.11239642
        + 1.0
            / (1.6132032 - 0.68124379 * b
                + a * (0.40370612
                    + 0.90148123 * b
                    + a * (-0.27087943
                        + 0.6122399 * b
                        + a * (0.00299215 - 0.45399568 * b - 0.14661872 * a))));
    let c_mid = 0.9
        * k
        * (1.0 / (1.0 / (l * mid_s).powi(4) + 1.0 / ((1.0 - l) * mid_t).powi(4)))
            .sqrt()
            .sqrt();
    let c0 = (1.0 / (1.0 / (l * 0.4).powi(2) + 1.0 / ((1.0 - l) * 0.8).powi(2))).sqrt();
    (c0, c_mid, c_max)
}

/// OKHSL (hue in degrees, saturation and lightness 0-1) to sRGB.
pub fn okhsl_to_rgb(hue: f64, saturation: f64, lightness: f64) -> Rgb {
    let l = okhsl_to_oklab_lightness(lightness);
    let mut lab = [l, 0.0, 0.0];
    if l > 0.0 && l < 1.0 && saturation > 0.0 {
        let angle = 2.0 * std::f64::consts::PI * (((hue % 360.0) + 360.0) % 360.0) / 360.0;
        let a = angle.cos();
        let b = angle.sin();
        let (c0, c_mid, c_max) = chroma_stops(l, a, b);
        let chroma = if saturation < 0.8 {
            let t = 1.25 * saturation;
            let k1 = 0.8 * c0;
            (t * k1) / (1.0 - (1.0 - k1 / c_mid) * t)
        } else {
            let t = 5.0 * (saturation - 0.8);
            let k1 = (0.2 * c_mid.powi(2) * 1.25f64.powi(2)) / c0;
            c_mid + (t * k1) / (1.0 - (1.0 - k1 / (c_max - c_mid)) * t)
        };
        lab = [l, chroma * a, chroma * b];
    }
    linear_srgb_to_rgb(oklab_to_linear_srgb(lab))
}

/// OKHSL channels: hue in degrees, saturation and lightness 0-1.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Okhsl {
    /// Hue in degrees (0 for grays).
    pub h: f64,
    /// Saturation, 0-1.
    pub s: f64,
    /// Lightness, 0-1.
    pub l: f64,
}

/// sRGB to OKHSL.
pub fn rgb_to_okhsl(rgb: Rgb) -> Okhsl {
    let [big_l, lab_a, lab_b] = rgb_to_oklab(rgb);
    let chroma = lab_a.hypot(lab_b);
    let lightness = oklab_to_okhsl_lightness(big_l);
    if chroma < 1e-9 || lightness <= 0.0 || lightness >= 1.0 {
        return Okhsl {
            h: 0.0,
            s: 0.0,
            l: lightness,
        };
    }
    let hue = (lab_b.atan2(lab_a).to_degrees() + 360.0) % 360.0;
    let (c0, c_mid, c_max) = chroma_stops(big_l, lab_a / chroma, lab_b / chroma);
    let saturation = if chroma < c_mid {
        let k1 = 0.8 * c0;
        0.8 * (chroma / (k1 + (1.0 - k1 / c_mid) * chroma))
    } else {
        let k1 = (0.2 * c_mid.powi(2) * 1.25f64.powi(2)) / c0;
        let offset = chroma - c_mid;
        0.8 + 0.2 * (offset / (k1 + (1.0 - k1 / (c_max - c_mid)) * offset))
    };
    Okhsl {
        h: hue,
        s: saturation.clamp(0.0, 1.0),
        l: lightness,
    }
}

/// OKLCH channels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Oklch {
    /// Lightness, 0-1.
    pub l: f64,
    /// Chroma, >= 0.
    pub c: f64,
    /// Hue in degrees.
    pub h: f64,
}

/// sRGB to OKLCH (upstream `colorToOklch`).
pub fn rgb_to_oklch(rgb: Rgb) -> Oklch {
    let [l, a, b] = rgb_to_oklab(rgb);
    Oklch {
        l,
        c: a.hypot(b),
        h: (b.atan2(a).to_degrees() + 360.0) % 360.0,
    }
}

fn in_srgb_gamut(linear: &Vector) -> bool {
    let epsilon = 1e-7;
    linear
        .iter()
        .all(|channel| *channel >= -epsilon && *channel <= 1.0 + epsilon)
}

/// OKLCH to sRGB with chroma reduction for out-of-gamut colours (upstream
/// `oklchToRgb`).
pub fn oklch_to_rgb(color: Oklch) -> Rgb {
    let radians = color.h.to_radians();
    let (sin, cos) = radians.sin_cos();
    let at_chroma = |chroma: f64| oklab_to_linear_srgb([color.l, chroma * cos, chroma * sin]);
    let direct = at_chroma(color.c);
    if in_srgb_gamut(&direct) {
        return linear_srgb_to_rgb(direct);
    }
    let mut linear = at_chroma(0.0);
    let mut low = 0.0;
    let mut high = color.c;
    for _ in 0..20 {
        let chroma = (low + high) / 2.0;
        let candidate = at_chroma(chroma);
        if in_srgb_gamut(&candidate) {
            low = chroma;
            linear = candidate;
        } else {
            high = chroma;
        }
    }
    linear_srgb_to_rgb(linear)
}

/// Format an sRGB triple as `#rrggbb`.
pub fn rgb_to_hex(rgb: Rgb) -> String {
    format!("#{:02x}{:02x}{:02x}", rgb.0, rgb.1, rgb.2)
}

/// Parse `#RGB` / `#RRGGBB`.
pub fn parse_hex(text: &str) -> Option<Rgb> {
    let digits = text.strip_prefix('#')?;
    if !digits.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let expanded: String = match digits.len() {
        3 => digits.chars().flat_map(|c| [c, c]).collect(),
        6 => digits.to_string(),
        _ => return None,
    };
    let channel = |range: std::ops::Range<usize>| u8::from_str_radix(&expanded[range], 16).ok();
    Some((channel(0..2)?, channel(2..4)?, channel(4..6)?))
}

/// Parse one CSS-ish number (upstream `NUMBER_PATTERN`), returning the value
/// and the unit suffix that followed it.
fn split_number(token: &str) -> Option<(f64, &str)> {
    let end = token
        .char_indices()
        .find(|(_, c)| !(c.is_ascii_digit() || matches!(c, '+' | '-' | '.' | 'e' | 'E')))
        .map_or(token.len(), |(index, _)| index);
    let (number, unit) = token.split_at(end);
    // `f64::from_str` accepts `inf` / `nan`; the character filter above
    // already excluded them, so only real numbers reach this.
    let value: f64 = number.parse().ok()?;
    value.is_finite().then_some((value, unit))
}

fn functional_args<'a>(text: &'a str, name: &str) -> Option<Vec<&'a str>> {
    let trimmed = text.trim();
    if trimmed.len() < name.len() + 2 || !trimmed[..name.len()].eq_ignore_ascii_case(name) {
        return None;
    }
    let inner = trimmed[name.len()..].trim_start().strip_prefix('(')?;
    let inner = inner.strip_suffix(')')?;
    let args: Vec<&str> = inner.split_whitespace().collect();
    (args.len() == 3).then_some(args)
}

/// Whether `text` is an `oklch(...)` / `okhsl(...)` literal (upstream's
/// `/^ok(lch|hsl)\(/i` test in `resolveVarRefs`).
pub fn is_functional_color(text: &str) -> bool {
    let lower = text.get(..6).map(str::to_ascii_lowercase);
    matches!(lower.as_deref(), Some("oklch(") | Some("okhsl("))
}

/// Parse a theme colour string — `#RGB`, `#RRGGBB`, `oklch(L C H)` or
/// `okhsl(H S L)` — into sRGB (upstream `parseColor`).
pub fn parse_color(text: &str) -> Result<Rgb, String> {
    let invalid = || format!("Invalid color value: {text}");
    if text.starts_with('#') {
        return parse_hex(text).ok_or_else(invalid);
    }
    if let Some(args) = functional_args(text, "oklch") {
        let (l, l_unit) = split_number(args[0]).ok_or_else(invalid)?;
        let (c, c_unit) = split_number(args[1]).ok_or_else(invalid)?;
        let (h, h_unit) = split_number(args[2]).ok_or_else(invalid)?;
        let l = match l_unit {
            "" => l,
            "%" => l / 100.0,
            _ => return Err(invalid()),
        };
        if !c_unit.is_empty() || !(h_unit.is_empty() || h_unit.eq_ignore_ascii_case("deg")) {
            return Err(invalid());
        }
        if !(0.0..=1.0).contains(&l) {
            return Err(format!("l must be between 0 and 1: {l}"));
        }
        if c < 0.0 {
            return Err(format!("c must not be negative: {c}"));
        }
        return Ok(oklch_to_rgb(Oklch {
            l,
            c,
            h: ((h % 360.0) + 360.0) % 360.0,
        }));
    }
    if let Some(args) = functional_args(text, "okhsl") {
        let (h, h_unit) = split_number(args[0]).ok_or_else(invalid)?;
        let (s, s_unit) = split_number(args[1]).ok_or_else(invalid)?;
        let (l, l_unit) = split_number(args[2]).ok_or_else(invalid)?;
        if !(h_unit.is_empty() || h_unit.eq_ignore_ascii_case("deg")) {
            return Err(invalid());
        }
        let percent = |value: f64, unit: &str| match unit {
            "" => Some(value),
            "%" => Some(value / 100.0),
            _ => None,
        };
        let s = percent(s, s_unit).ok_or_else(invalid)?;
        let l = percent(l, l_unit).ok_or_else(invalid)?;
        if !(0.0..=1.0).contains(&s) {
            return Err(format!("s must be between 0 and 1: {s}"));
        }
        if !(0.0..=1.0).contains(&l) {
            return Err(format!("l must be between 0 and 1: {l}"));
        }
        return Ok(okhsl_to_rgb(h, s, l));
    }
    Err(invalid())
}

/// The xterm-256 palette entry as sRGB (upstream `indexedToRgb`).
pub fn indexed_to_rgb(index: u8) -> Rgb {
    const BASIC: [Rgb; 16] = [
        (0, 0, 0),
        (128, 0, 0),
        (0, 128, 0),
        (128, 128, 0),
        (0, 0, 128),
        (128, 0, 128),
        (0, 128, 128),
        (192, 192, 192),
        (128, 128, 128),
        (255, 0, 0),
        (0, 255, 0),
        (255, 255, 0),
        (0, 0, 255),
        (255, 0, 255),
        (0, 255, 255),
        (255, 255, 255),
    ];
    const CUBE: [u8; 6] = [0, 95, 135, 175, 215, 255];
    if index < 16 {
        return BASIC[index as usize];
    }
    if index < 232 {
        let cube = (index - 16) as usize;
        return (CUBE[cube / 36], CUBE[(cube % 36) / 6], CUBE[cube % 6]);
    }
    let gray = 8 + (index - 232) * 10;
    (gray, gray, gray)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_and_long_hex_parse() {
        assert_eq!(parse_color("#fff"), Ok((255, 255, 255)));
        assert_eq!(parse_color("#1A2b3C"), Ok((0x1a, 0x2b, 0x3c)));
        assert!(parse_color("#12345").is_err());
    }

    #[test]
    fn okhsl_extremes_are_black_and_white() {
        assert_eq!(parse_color("okhsl(0 0% 0%)"), Ok((0, 0, 0)));
        assert_eq!(parse_color("okhsl(0 0% 100%)"), Ok((255, 255, 255)));
    }

    #[test]
    fn oklch_out_of_gamut_maps_to_white() {
        assert_eq!(parse_color("oklch(100% 0.3 150)"), Ok((255, 255, 255)));
        assert_eq!(parse_color("OKLCH(0 0 0deg)"), Ok((0, 0, 0)));
    }

    #[test]
    fn okhsl_round_trips_through_rgb() {
        let rgb = parse_color("okhsl(295 50% 67%)").unwrap();
        let back = rgb_to_okhsl(rgb);
        assert!((back.h - 295.0).abs() < 2.0, "{back:?}");
        assert!((back.l - 0.67).abs() < 0.01, "{back:?}");
    }

    #[test]
    fn garbage_is_rejected() {
        assert!(parse_color("okhsl(1 2)").is_err());
        assert!(parse_color("okhsl(1 200% 50%)").is_err());
        assert!(parse_color("blue").is_err());
    }
}
