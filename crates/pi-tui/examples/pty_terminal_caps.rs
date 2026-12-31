//! Emit frames through `ProcessTerminal` so a real pty can inspect the byte
//! stream this driver produces.
//!
//! `scripts/pty_terminal_caps.py` runs this under a pty and asserts on the
//! raw stdout bytes: that `?1004h` is requested, that a synchronized-output
//! pair brackets each frame, and that nothing is left on when we exit.

use std::io::Write;

use ratatui::layout::Rect;
use ratatui::widgets::Paragraph;
use ratatui::Frame;

use pi_tui::terminal::ProcessTerminal;
use pi_tui::Terminal;

fn paint(frame: &mut Frame) {
    let area = frame.area();
    frame.render_widget(
        Paragraph::new("pty-caps"),
        Rect {
            x: area.x,
            y: area.y,
            width: area.width,
            height: 1,
        },
    );
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut term = ProcessTerminal::new()?;

    // Two frames, so the harness can assert every frame is bracketed and
    // that the pairs nest rather than overlap.
    term.draw(paint)?;
    term.draw(paint)?;

    let rows = term.size()?.height;
    term.exit()?;

    // Written after `exit` so it cannot interleave with the escape stream.
    println!("DRIVER_ROWS={rows}");
    std::io::stdout().flush()?;
    Ok(())
}
