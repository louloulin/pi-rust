//! The `pi-tui` text surface, diffed against the real upstream build.
//!
//! `visibleWidth` / `stripTerminalSequences` / `truncateToWidth` /
//! `wrapTextWithAnsi` are public SDK exports, so their answers are observable
//! by extensions and have to be upstream's answers, not close ones. The
//! recording in `fixtures/tui_node.json` was produced by
//! `fixtures/tui_probe.mjs` running against `@earendil-works/pi-tui` under
//! node v24.16.0.
//!
//! # Why the width half is a fixture and not a handful of assertions
//!
//! Upstream's `graphemeWidth` is `get-east-asian-width` plus the legacy
//! `wcwidth` corrections that `string-width` applies. No Rust crate
//! reproduces that combination: `unicode-width` implements modern UAX #11
//! instead, and the two were measured disagreeing on **317 of the 63,456**
//! BMP code points and on **18 of 380,736** two-code-point clusters. Both
//! numbers are zero now, and the only thing keeping them zero is a fixture
//! wide enough to notice when they stop being.
//!
//! The `bmp` field is the whole BMP as one digit per code point, and `plane1`
//! to `plane3` are the three planes that hold every unassigned code point, so
//! a regression names the code point in the diff instead of hiding inside a
//! summary count.

use pi_extensions::tui::{strip_terminal_sequences, truncate_to_width, visible_width, wrap_text};
use serde_json::Value;

fn baseline() -> Value {
    serde_json::from_str(include_str!("fixtures/tui_node.json")).expect("baseline parses")
}

/// Diff one digit-per-code-point plane against node.
///
/// The BMP, plane 1, plane 2 and plane 3 are the same question asked four
/// times over, so they share one reader. `surrogates` is only ever true for the
/// BMP, and the placeholder slot exists so that a hole cannot shift every code
/// point after it by 2048 — the reader addresses the string by offset.
fn diff_plane(
    baseline: &Value,
    start_key: &str,
    digits_key: &str,
    label: &str,
) -> Result<usize, String> {
    let start = baseline[start_key].as_u64().expect(start_key) as u32;
    let digits = baseline[digits_key].as_str().expect(digits_key);
    let mut checked = 0usize;
    let mut failures = Vec::new();
    for (offset, digit) in digits.bytes().enumerate() {
        if digit == b'x' {
            continue;
        }
        let code_point = start + offset as u32;
        let Some(character) = char::from_u32(code_point) else {
            continue;
        };
        let want = (digit - b'0') as usize;
        let got = visible_width(&character.to_string());
        checked += 1;
        if got != want {
            failures.push(format!("U+{code_point:04X} want={want} got={got}"));
        }
    }
    if failures.is_empty() {
        Ok(checked)
    } else {
        Err(format!(
            "{} of {checked} {label} code points disagree with node:\n{}",
            failures.len(),
            failures
                .iter()
                .take(30)
                .cloned()
                .collect::<Vec<_>>()
                .join("\n")
        ))
    }
}

#[test]
fn visible_width_matches_node_on_every_bmp_code_point() {
    let baseline = baseline();
    let checked = diff_plane(&baseline, "bmpStart", "bmp", "BMP").expect("BMP matches");
    assert!(checked > 60_000, "only checked {checked} code points");
}

#[test]
fn visible_width_matches_node_on_every_code_point_of_planes_1_to_3() {
    let baseline = baseline();
    // These three planes are where every unassigned code point lives, and
    // therefore where `WIDE_BY_DEFAULT` in `width.rs` is load-bearing: 916 of
    // the 196,608 answers below come from that table and from nothing else. A
    // stride sample missed all ten that were wrong when the table was missing,
    // so the gate is the full planes or it is nothing.
    for (start_key, digits_key, label) in [
        ("plane1Start", "plane1", "plane 1"),
        ("plane2Start", "plane2", "plane 2"),
        ("plane3Start", "plane3", "plane 3"),
    ] {
        let checked = diff_plane(&baseline, start_key, digits_key, label)
            .unwrap_or_else(|message| panic!("{message}"));
        assert_eq!(checked, 65_536, "{label} is not complete");
    }
}

#[test]
fn visible_width_matches_node_on_the_astral_stride() {
    let baseline = baseline();
    let cases = baseline["astral"].as_array().expect("astral");
    let mut failures = Vec::new();
    for case in cases {
        let code_point = case[0].as_u64().expect("code point") as u32;
        let want = case[1].as_u64().expect("width") as usize;
        let Some(character) = char::from_u32(code_point) else {
            continue;
        };
        let got = visible_width(&character.to_string());
        if got != want {
            failures.push(format!("U+{code_point:05X} want={want} got={got}"));
        }
    }
    assert!(
        failures.is_empty(),
        "{} astral code points disagree:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

#[test]
fn visible_width_matches_node_on_multi_code_point_clusters() {
    let baseline = baseline();
    let mut failures = Vec::new();
    let mut checked = 0usize;
    for key in ["clusters", "sequences"] {
        let Some(cases) = baseline[key].as_array() else {
            continue;
        };
        for case in cases {
            let text = case[0].as_str().expect("text");
            let want = case[1].as_u64().expect("width") as usize;
            checked += 1;
            let got = visible_width(text);
            if got != want {
                failures.push(format!("{text:?} want={want} got={got}"));
            }
        }
    }
    assert!(checked > 500, "only checked {checked} clusters");
    assert!(
        failures.is_empty(),
        "{} of {checked} clusters disagree with node:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

#[test]
fn strip_terminal_sequences_matches_node() {
    let baseline = baseline();
    let cases = baseline["strip"].as_array().expect("strip");
    let mut failures = Vec::new();
    for case in cases {
        let text = case[0].as_str().expect("text");
        let want = case[1].as_str().expect("stripped");
        let got = strip_terminal_sequences(text);
        if got != want {
            failures.push(format!("{text:?} want={want:?} got={got:?}"));
        }
    }
    assert!(
        failures.is_empty(),
        "{} of {} strip cases disagree:\n{}",
        failures.len(),
        cases.len(),
        failures.join("\n")
    );
}

#[test]
fn truncate_to_width_matches_node() {
    let baseline = baseline();
    let cases = baseline["truncate"].as_array().expect("truncate");
    let mut failures = Vec::new();
    for case in cases {
        let text = case[0].as_str().expect("text");
        let max_width = case[1].as_u64().expect("maxWidth") as usize;
        let ellipsis = case[2].as_str().expect("ellipsis");
        let pad = case[3].as_bool().expect("pad");
        let want = case[4].as_str().expect("result");
        let got = truncate_to_width(text, max_width, ellipsis, pad);
        if got != want {
            failures.push(format!(
                "{text:?} @{max_width} ellipsis={ellipsis:?} pad={pad} want={want:?} got={got:?}"
            ));
        }
    }
    assert!(
        failures.is_empty(),
        "{} of {} truncate cases disagree:\n{}",
        failures.len(),
        cases.len(),
        failures.join("\n")
    );
}

#[test]
fn wrap_text_matches_node() {
    let baseline = baseline();
    let cases = baseline["wrap"].as_array().expect("wrap");
    let mut failures = Vec::new();
    for case in cases {
        let text = case[0].as_str().expect("text");
        let width = case[1].as_u64().expect("width") as usize;
        let want: Vec<&str> = case[2]
            .as_array()
            .expect("lines")
            .iter()
            .map(|line| line.as_str().expect("line"))
            .collect();
        let got = wrap_text(text, width);
        if got != want {
            failures.push(format!("{text:?} @{width} want={want:?} got={got:?}"));
        }
    }
    assert!(
        failures.is_empty(),
        "{} of {} wrap cases disagree:\n{}",
        failures.len(),
        cases.len(),
        failures.join("\n")
    );
}
