//! Hidden `/debug` — dump the rendered transcript and the agent messages.
//!
//! Upstream `handleDebugCommand` (`interactive-mode.ts:6959`) writes
//! `<agent dir>/pi-debug.log` with the terminal size, every rendered line with
//! its visible width (JSON-escaped), and the agent messages as JSONL.

use std::path::{Path, PathBuf};

/// Upstream `getDebugLogPath`: `<agent dir>/pi-debug.log`.
pub fn debug_log_path(agent_dir: &Path) -> PathBuf {
    agent_dir.join("pi-debug.log")
}

/// The debug log body.
pub fn debug_log_contents(
    timestamp: &str,
    width: u16,
    height: u16,
    lines: &[String],
    messages: &[pi_protocol::Message],
) -> String {
    let mut out = vec![
        format!("Debug output at {timestamp}"),
        format!("Terminal: {width}x{height}"),
        format!("Total lines: {}", lines.len()),
        String::new(),
        "=== All rendered lines with visible widths ===".to_string(),
    ];
    for (index, line) in lines.iter().enumerate() {
        let escaped = serde_json::to_string(line).unwrap_or_default();
        out.push(format!(
            "[{index}] (w={}) {escaped}",
            pi_tui::visible_width(line)
        ));
    }
    out.push(String::new());
    out.push("=== Agent messages (JSONL) ===".to_string());
    for message in messages {
        out.push(serde_json::to_string(message).unwrap_or_default());
    }
    out.push(String::new());
    out.join("\n")
}

/// Write the log, creating the directory. Returns the path written.
pub fn write_debug_log(agent_dir: &Path, contents: &str) -> std::io::Result<PathBuf> {
    let path = debug_log_path(agent_dir);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&path, contents)?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_lines_with_widths_and_messages() {
        let text = debug_log_contents("now", 80, 24, &["hi".to_string()], &[]);
        assert!(text.contains("Terminal: 80x24"));
        assert!(text.contains("[0] (w=2) \"hi\""));
        assert!(text.contains("=== Agent messages (JSONL) ==="));
    }
}
