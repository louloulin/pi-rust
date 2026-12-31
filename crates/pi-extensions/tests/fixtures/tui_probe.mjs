// Probe: the four `@earendil-works/pi-tui` text exports, recorded against the
// real upstream build. Runs verbatim under node; the recording is
// fixtures/tui_node.json.
//
// The width half is the reason this file exists at all. `visibleWidth` is
// upstream's `get-east-asian-width` plus the legacy `wcwidth` corrections that
// `string-width` applies, and no Rust crate reproduces that combination — the
// closest, `unicode-width`, implements modern UAX #11 instead and was measured
// disagreeing on 317 of the 63,456 BMP code points and on 18 of 380,736
// two-code-point clusters. Both numbers are zero now, and this probe is what
// keeps them zero: a fixture of the full BMP and of planes 2 and 3, one digit
// per code point, plus the multi-code-point classes that ever diverged, fails
// the moment a Unicode data upgrade or a rewrite of `grapheme_width` moves an
// answer.
//
// To re-record, run this against a build of `packages/tui`:
//
//   node --experimental-strip-types tests/fixtures/tui_probe.mjs > tests/fixtures/tui_node.json
//
// after `npm run build` in `packages/tui`, with `@earendil-works/pi-tui`
// resolving to that build (a workspace link, or a `paths` entry in the
// package.json of whatever directory it is run from).
import { visibleWidth, stripTerminalSequences, truncateToWidth, wrapTextWithAnsi } from "@earendil-works/pi-tui";

const BMP_START = 0x20;
const BMP_END = 0xffff;

// -- width: every code point of the BMP, as one digit each -------------------
// Widths above 2 are recorded as "3": nothing in the corpus reaches one, and
// a saturating bucket keeps the file a plain ASCII string that diffs by eye.
let bmp = "";
for (let cp = BMP_START; cp <= BMP_END; cp++) {
  // A surrogate has no `String.fromCodePoint`, so its slot is filled with a
  // placeholder rather than skipped: the reader addresses this string by
  // offset and a hole would shift every code point after U+D7FF by 2048.
  if (cp >= 0xd800 && cp <= 0xdfff) {
    bmp += "x";
    continue;
  }
  const width = visibleWidth(String.fromCodePoint(cp));
  bmp += width > 2 ? "3" : String(width);
}

// -- width: planes 1, 2 and 3, in full -----------------------------------------
// These three planes are the only place the `@missing` rules in
// EastAsianWidth.txt are still observable, because they hold every unassigned
// code point that still defaults to `W`. A stride sample missed exactly that:
// ten unassigned code points in U+18E17..U+19180 all answer 2 upstream and 1
// without the rule, and a stride of 97 skipped all ten. 196,608 cases is
// 192 KiB of digits, which is the cheapest way to make sure the rule cannot
// rot.
let plane1 = "";
for (let cp = 0x10000; cp <= 0x1ffff; cp++) {
  const width = visibleWidth(String.fromCodePoint(cp));
  plane1 += width > 2 ? "3" : String(width);
}
let plane2 = "";
for (let cp = 0x20000; cp <= 0x2ffff; cp++) {
  const width = visibleWidth(String.fromCodePoint(cp));
  plane2 += width > 2 ? "3" : String(width);
}
let plane3 = "";
for (let cp = 0x30000; cp <= 0x3ffff; cp++) {
  const width = visibleWidth(String.fromCodePoint(cp));
  plane3 += width > 2 ? "3" : String(width);
}

// -- width: the rest of the supplementary planes, on a stride -----------------
// A full sweep of plane 1 and 2 is 130k more cases for very few extra emoji; a
// stride of 97 still lands on the block starts and on a spread of the
// pictographs, which is where every disagreement was.
const astral = [];
for (let cp = 0x10000; cp <= 0x10ffff; cp += 97) {
  if (cp >= 0x1d800 && cp <= 0x1dfff) continue; // surrogate pair range
  astral.push([cp, visibleWidth(String.fromCodePoint(cp))]);
}

// -- width: two-code-point clusters -----------------------------------------
// One suffix per `Extend` class, applied to the bases whose width is
// interesting. Striding the whole BMP here would be 127k cases and a
// three-megabyte fixture; the classes below are the ones that ever disagreed,
// and the stride is there so a regression in an unexpected block still lands.
const SUFFIXES = ["\u{fe0f}", "\u{fe0e}", "\u{20e3}", "\u{200d}", "\u{e0100}"];

// Hangul Jamo medials and finals, the halfwidth kana voiced marks, the
// Khmer currency symbols `unicode-width` calls wide, `Emoji_Component`, the
// regional indicators, the format characters and the default-ignorables.
const HOT_BASES = [
  0x0600, 0x0601, 0x0605, 0x06dd, 0x070f, 0x08e2, 0x110bd, 0x110cd,
  0x1160, 0x1161, 0x1175, 0x11a8, 0x11ff, 0x17a4, 0x17b5, 0x17d8,
  0x200b, 0x2060, 0xfeff, 0x9be, 0x9d7, 0xb3e, 0xb57, 0xbbe, 0xbd7,
  0xd7e, 0x65f, 0xf7f, 0x102b, 0x102c, 0x1031, 0x1033, 0x1035,
  0x1038, 0x103a, 0x103e, 0xff66, 0xff9e, 0xff9f, 0x23, 0x2a, 0x30,
  0x31, 0x39, 0xa9, 0xae, 0x2764, 0x263a, 0x26a0, 0x1f1e6, 0x1f1e7,
  0x1f1ef, 0x1f600, 0x1f680, 0x1f9d1, 0x1f3f4, 0xe0067, 0xe007f,
  0xe0100, 0x301, 0x200d,
];
const bases = new Set(HOT_BASES);
for (let cp = BMP_START; cp <= BMP_END; cp += 101) {
  if (cp >= 0xd800 && cp <= 0xdfff) continue;
  bases.add(cp);
}
const clusters = [];
for (const cp of [...bases].sort((a, b) => a - b)) {
  const base = String.fromCodePoint(cp);
  for (const suffix of SUFFIXES) {
    clusters.push([base + suffix, visibleWidth(base + suffix)]);
  }
}

// -- the emoji sequences the state machine actually has to get right ---------
// None of these are reachable by striding the BMP: they are multi-code-point
// sequences, and they are the reason `unicode-width` is in the graph at all.
const SEQUENCES = [
  "👨‍👩‍👧", "👨‍👩‍👧‍👦", "🧑‍🤝‍🧑", "👩🏽‍🚀", "🧑🏿‍🦯", "🏳️‍🌈", "🏴󠁧󠁢󠁳󠁣󠁴󠁿",
  "🇨🇳", "🇺🇸", "🇯🇵", "🇦", "🇦🇧", "1️⃣", "#️⃣", "*️⃣", "0️", "©️", "®️", "☺️",
  "❤️", "⚠️", "👍🏽", "👍🏿", "🫱🏻‍🫲🏼", "e\u0301", "각", "กำ", "؋", "ำ",
];
const sequences = SEQUENCES.map((s) => [s, visibleWidth(s)]);

// -- strip --------------------------------------------------------------------
const STRIP_CASES = [
  "plain", "\x1b[1mbold\x1b[0m", "a\x1b]0;t\x07b", "a\x1b]0;t\x1b\\b",
  "a\x1b[b", "a\x1b[1;2", "a\x1b", "中\x1b[0m文", "\x9b1mbold\x9b0m",
  "a\x1b[2Jclear", "a\x1b[0K", "a\x1b[5H", "a\x1b[3@", "a\x1b[1 p",
  "\x1b_pi:c\x07text", "\x1b[38;2;1;2;3mX", "\x1b]8;;https://x\x1b\\link\x1b]8;;\x1b\\",
];
const strip = STRIP_CASES.map((s) => [s, stripTerminalSequences(s)]);

// -- truncate -----------------------------------------------------------------
// Each case is [text, maxWidth, ellipsis, pad].
const TRUNCATE_CASES = [
  ["hello", 10, "...", false], ["hello world", 8, "...", false],
  ["hello", 2, "...", false], ["hello", 1, "...", false],
  ["ab", 5, "...", true], ["hello", 0, "...", false],
  ["中文", 3, "…", false], ["中文中文", 3, "…", false],
  ["\u{1f680}\u{1f680}", 3, "…", false], ["\u{1f680}\u{1f680}", 4, "…", false],
  ["\x1b[31mhello world\x1b[0m", 8, "...", false],
  ["hello \x1b[31mworld", 8, "...", false],
  ["\x1b[31mhello world", 8, "...", false],
  ["\x1b]8;;https://x\x07hello world", 8, "...", false],
  ["\x1b]8;;https://x\x1b\\hello world", 8, "...", false],
  ["a\tb\tc", 6, "...", false], ["a\tb\tc", 6, "…", true],
  ["中文中文中文", 5, "...", true], ["hello world", 20, "...", false],
  ["hello", 10, "", false], ["hello world", 5, "", false],
  ["\x1b[4munderlined text here\x1b[0m", 10, "...", false],
  ["각각각각", 4, "…", false], ["กำกำ", 4, "…", false],
];
const truncate = TRUNCATE_CASES.map(([t, w, e, p]) => [t, w, e, p, truncateToWidth(t, w, e, p)]);

// -- wrap --------------------------------------------------------------------
// Each case is [text, width].
const WRAP_CASES = [
  ["", 10], ["ab", 0], ["abc", 0], ["", 0], ["one two", 100], ["one two three", 7], ["abcdefgh", 3],
  ["aa bb", 2], ["a\nb\r\nc\rd", 10], ["a\n\nb", 10], ["ab", 0],
  ["中文中文", 4], ["中文 中文", 4], ["中文中文中文", 4],
  ["中文 中文 中文 中文", 5], ["ひらがなカタカナ", 3], ["ひらがなカタカナ", 5],
  ["abcdef gh", 4], ["한글한글한글", 4], ["ㄅㄆㄇㄈ", 4], ["〆々ヽヾ", 4],
  ["\x1b[31mone two three four\x1b[0m", 10],
  ["\x1b[4munderlined words here\x1b[24m", 8],
  ["\x1b[41mone two three\x1b[0m", 7],
  ["a\x1b[31mb\x1b[32mc d e f g h\x1b[0m", 4],
  ["\x1b[41m\x1b[97mhigh contrast bg\x1b[0m", 6],
  ["\x1b[1mbold text that wraps\x1b[0m", 7],
  ["\x1b[38;5;240mindexed colour text\x1b[0m", 10],
  ["\x1b[38;2;10;20;30mtruecolour text here\x1b[0m", 10],
  ["\x1b]8;;https://x.dev\x07link text here\x1b]8;;\x07", 6],
  ["\x1b]8;;https://x.dev\x1b\\link text\x1b]8;;\x1b\\", 6],
  ["\x1b]8;id=1;https://x.dev\x07link text\x1b]8;;\x07", 6],
  ["\x1b[31mred line\x1b[0m plain continuation text", 12],
  ["one two\nthree four five", 8],
  ["supercalifragilisticexpialidocious", 8],
  ["\x1b[31m\x1b[4mboth styled text here\x1b[0m", 8],
  ["\x1b]8;;https://x.dev\x07\x1b[31mstyled link text\x1b[0m\x1b]8;;\x07", 8],
];
const wrap = WRAP_CASES.map(([t, w]) => [t, w, wrapTextWithAnsi(t, w)]);

process.stdout.write(
  JSON.stringify(
    {
      bmpStart: BMP_START,
      bmpEnd: BMP_END,
      bmp,
      plane1Start: 0x10000,
      plane1,
      plane2Start: 0x20000,
      plane2,
      plane3Start: 0x30000,
      plane3,
      astral,
      clusters,
      sequences,
      strip,
      truncate,
      wrap,
    },
    null,
    0,
  ) + "\n",
);
