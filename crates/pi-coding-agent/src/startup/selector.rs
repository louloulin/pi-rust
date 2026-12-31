//! A minimal inline selector for prompts that run before the TUI starts
//! (upstream `showStartupSelector`, `cli/startup-ui.ts`).
//!
//! It draws the title and the options below the cursor, reads keys in raw
//! mode, and erases itself when answered, so the TUI starts on a clean
//! screen. Keys resolve through the `tui.select.*` keybinding ids.

use std::io::{IsTerminal, Write};

use crossterm::{cursor, execute, queue, style, terminal};
use pi_tui::input::InputEvent;

/// Whether an inline prompt can be shown: both stdin and stdout are a
/// terminal.
pub fn is_available() -> bool {
    std::io::stdin().is_terminal() && std::io::stdout().is_terminal()
}

/// Show `title` and `options`, return the picked index, or `None` when the
/// user cancelled or no terminal is available.
pub fn select(title: &str, options: &[String]) -> Option<usize> {
    select_from(title, options, 0)
}

/// [`select`] with the cursor starting on `initial`.
pub fn select_from(title: &str, options: &[String], initial: usize) -> Option<usize> {
    if options.is_empty() || !is_available() {
        return None;
    }
    terminal::enable_raw_mode().ok()?;
    let mut out = std::io::stdout();
    let mut index = initial.min(options.len() - 1);
    let mut drawn = 0u16;
    let result = loop {
        drawn = match draw(&mut out, title, options, index, drawn) {
            Ok(rows) => rows,
            Err(_) => break None,
        };
        let Ok(event) = crossterm::event::read() else {
            break None;
        };
        let Some(event) = pi_tui::app::App::translate_event(event) else {
            continue;
        };
        if !matches!(event, InputEvent::Key(_)) {
            continue;
        }
        let keybindings = pi_tui::keybindings::get_keybindings();
        let matches = |id: &str, builtin: &[&str]| {
            pi_tui::keybindings::matches_with_fallback(&keybindings, &event, id, builtin)
        };
        if matches("tui.select.up", &["up", "k"]) {
            index = index.saturating_sub(1);
        } else if matches("tui.select.down", &["down", "j"]) {
            index = (index + 1).min(options.len() - 1);
        } else if matches("tui.select.confirm", &["enter"]) {
            break Some(index);
        } else if matches("tui.select.cancel", &["escape", "ctrl+c"]) {
            break None;
        }
    };
    let _ = erase(&mut out, drawn);
    let _ = terminal::disable_raw_mode();
    result
}

/// Draw the prompt, replacing the `previous` rows drawn before. Returns
/// the number of rows drawn.
fn draw(
    out: &mut impl Write,
    title: &str,
    options: &[String],
    index: usize,
    previous: u16,
) -> std::io::Result<u16> {
    erase(out, previous)?;
    let width = terminal::size().map_or(80, |(cols, _)| cols.max(10)) as usize - 1;
    let fit = |line: &str| -> String { line.chars().take(width).collect() };
    let mut rows: Vec<(String, bool)> = Vec::new();
    for line in title.lines() {
        rows.push((fit(line), false));
    }
    rows.push((String::new(), false));
    for (position, option) in options.iter().enumerate() {
        let selected = position == index;
        let prefix = if selected { "→ " } else { "  " };
        rows.push((fit(&format!("{prefix}{option}")), selected));
    }
    rows.push((String::new(), false));
    rows.push((fit("↑↓ navigate  enter select  esc cancel"), false));
    for (line, highlighted) in &rows {
        if *highlighted {
            queue!(
                out,
                style::SetAttribute(style::Attribute::Bold),
                style::Print(line),
                style::SetAttribute(style::Attribute::Reset)
            )?;
        } else {
            queue!(out, style::Print(line))?;
        }
        queue!(out, style::Print("\r\n"))?;
    }
    out.flush()?;
    Ok(u16::try_from(rows.len()).unwrap_or(u16::MAX))
}

/// Move up over `rows` drawn rows and clear them.
fn erase(out: &mut impl Write, rows: u16) -> std::io::Result<()> {
    if rows > 0 {
        execute!(
            out,
            cursor::MoveUp(rows),
            cursor::MoveToColumn(0),
            terminal::Clear(terminal::ClearType::FromCursorDown)
        )?;
    }
    Ok(())
}
