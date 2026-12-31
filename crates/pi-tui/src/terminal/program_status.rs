//! Program Status Protocol (OSC 7501): a program tells the terminal whether it
//! is idle, working, blocked on the user, done, or failed. Port of
//! `packages/tui/src/program-status.ts`; only the root record is supported.

/// State reported to the terminal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProgramState {
    /// Waiting for input.
    Idle,
    /// Busy.
    Working,
    /// Waiting on the user.
    Blocked,
    /// Finished.
    Done,
    /// Failed.
    Error,
    /// Removes the status instead of reporting one.
    Clear,
}

impl ProgramState {
    fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Working => "working",
            Self::Blocked => "blocked",
            Self::Done => "done",
            Self::Error => "error",
            Self::Clear => "clear",
        }
    }
}

/// What a blocked program waits for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlockedKind {
    /// A tool permission prompt.
    Permission,
    /// A question for the user.
    Question,
    /// A login prompt.
    Auth,
}

impl BlockedKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Permission => "permission",
            Self::Question => "question",
            Self::Auth => "auth",
        }
    }
}

/// A status report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProgramStatus {
    /// Reported state.
    pub state: ProgramState,
    /// Stable program name, `[A-Za-z0-9_.+-]{1,32}`. Other values are omitted.
    pub app: Option<String>,
    /// Only sent when `state` is [`ProgramState::Blocked`].
    pub kind: Option<BlockedKind>,
    /// One human-readable line. Control characters become spaces; longer text
    /// is cut to the spec limit.
    pub message: Option<String>,
}

/// Feature detection query. A supporting terminal replies with the same body.
pub const PROGRAM_STATUS_QUERY: &str = "\x1b]7501;?\x1b\\";

/// Decoded `msg` limit. Its base64 encoding stays under the 2732-byte limit.
const MAX_MESSAGE_BYTES: usize = 2048;

/// True for the reply to [`PROGRAM_STATUS_QUERY`]. Later spec revisions may
/// add pairs after the `?`.
pub fn is_program_status_reply(sequence: &str) -> bool {
    let Some(rest) = sequence.strip_prefix("\x1b]7501;?") else {
        return false;
    };
    let body = rest
        .strip_suffix('\x07')
        .or_else(|| rest.strip_suffix("\x1b\\"));
    body.is_some_and(|body| !body.contains(['\x07', '\x1b']))
}

fn valid_app(app: &str) -> bool {
    (1..=32).contains(&app.len())
        && app
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'+' | b'-'))
}

fn is_control(c: char) -> bool {
    matches!(c, '\u{0}'..='\u{1f}' | '\u{7f}'..='\u{9f}')
}

fn truncate_utf8(text: &str, max_bytes: usize) -> &str {
    if text.len() <= max_bytes {
        return text;
    }
    let mut end = max_bytes;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |acc, (i, b)| acc | (u32::from(*b) << (16 - 8 * i)));
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(ALPHABET[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// Encode a status report. Terminals discard reports whose text contains
/// control characters, so they are replaced.
pub fn format_program_status(status: &ProgramStatus) -> String {
    let mut pairs = vec![format!("state={}", status.state.as_str())];
    if let Some(app) = status.app.as_deref().filter(|app| valid_app(app)) {
        pairs.push(format!("app={app}"));
    }
    if let (ProgramState::Blocked, Some(kind)) = (status.state, status.kind) {
        pairs.push(format!("kind={}", kind.as_str()));
    }
    // Runs of control characters collapse to one space, as in upstream.
    let mut cleaned = String::new();
    let mut in_control = false;
    for c in status.message.as_deref().unwrap_or("").chars() {
        if is_control(c) {
            if !in_control {
                cleaned.push(' ');
            }
            in_control = true;
        } else {
            cleaned.push(c);
            in_control = false;
        }
    }
    let message = truncate_utf8(cleaned.trim(), MAX_MESSAGE_BYTES);
    if !message.is_empty() {
        pairs.push(format!("msg={}", base64(message.as_bytes())));
    }
    format!("\x1b]7501;{}\x1b\\", pairs.join(":"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status(state: ProgramState) -> ProgramStatus {
        ProgramStatus {
            state,
            app: None,
            kind: None,
            message: None,
        }
    }

    fn decode_message(sequence: &str) -> Option<String> {
        let start = sequence.find(":msg=")? + 5;
        let end = sequence[start..]
            .find('\x1b')
            .map_or(sequence.len(), |i| start + i);
        let value = sequence[start..end].trim_end_matches('=');
        let mut bits = 0u32;
        let mut count = 0;
        let mut bytes = Vec::new();
        for c in value.chars() {
            let v =
                "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/".find(c)? as u32;
            bits = bits << 6 | v;
            count += 6;
            if count >= 8 {
                count -= 8;
                bytes.push((bits >> count & 0xff) as u8);
            }
        }
        String::from_utf8(bytes).ok()
    }

    #[test]
    fn base64_matches_reference_vectors() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"Allow bash?"), "QWxsb3cgYmFzaD8=");
    }

    #[test]
    fn encodes_state_app_kind_and_message() {
        let sequence = format_program_status(&ProgramStatus {
            state: ProgramState::Blocked,
            app: Some("pi".into()),
            kind: Some(BlockedKind::Permission),
            message: Some("Allow bash?".into()),
        });
        assert_eq!(
            sequence,
            "\x1b]7501;state=blocked:app=pi:kind=permission:msg=QWxsb3cgYmFzaD8=\x1b\\"
        );
        assert_eq!(
            format_program_status(&status(ProgramState::Clear)),
            "\x1b]7501;state=clear\x1b\\"
        );
    }

    #[test]
    fn omits_kind_outside_blocked_invalid_app_and_empty_message() {
        let sequence = format_program_status(&ProgramStatus {
            state: ProgramState::Working,
            app: Some("my app".into()),
            kind: Some(BlockedKind::Auth),
            message: Some(" \n ".into()),
        });
        assert_eq!(sequence, "\x1b]7501;state=working\x1b\\");
        let mut s = status(ProgramState::Idle);
        s.app = Some("a".repeat(32));
        assert!(format_program_status(&s).contains(&format!(":app={}\x1b", "a".repeat(32))));
        s.app = Some("a".repeat(33));
        assert!(!format_program_status(&s).contains("app="));
    }

    #[test]
    fn replaces_control_characters() {
        let mut s = status(ProgramState::Error);
        s.message = Some("first\nsecond\x1b[31m\u{9b}third\t".into());
        assert_eq!(
            decode_message(&format_program_status(&s)).as_deref(),
            Some("first second [31m third")
        );
    }

    #[test]
    fn cuts_long_messages_at_a_utf8_boundary() {
        let mut s = status(ProgramState::Working);
        s.app = Some("pi".into());
        s.message = Some("é".repeat(2000));
        let sequence = format_program_status(&s);
        let message = decode_message(&sequence).unwrap();
        assert_eq!(message, "é".repeat(1024));
        assert!(sequence.len() <= 4096);
    }

    #[test]
    fn recognises_the_query_reply() {
        assert!(is_program_status_reply("\x1b]7501;?\x1b\\"));
        assert!(is_program_status_reply("\x1b]7501;?\x07"));
        assert!(is_program_status_reply("\x1b]7501;?version=2\x1b\\"));
        assert!(!is_program_status_reply("\x1b]7501;state=idle\x1b\\"));
        assert!(!is_program_status_reply("\x1b]11;rgb:0000/0000/0000\x07"));
    }
}
