//! What `nk --stay` shows after leaving an instance entered from the selector:
//! how the entry ended, then a choice between the selector and quitting.

use crate::Result;
use crossterm::{
    event::{self, Event, KeyCode, KeyEventKind, KeyModifiers},
    style::Stylize,
    terminal,
};
use std::io::{self, Write};

/// Undo terminal modes a guest program may have left on, for example when it
/// crashed while drawing in red on the alternate screen: attributes, cursor
/// visibility, the alternate screen, mouse reporting, bracketed paste,
/// application cursor and keypad keys, and the line-drawing character set.
///
/// The alternate screen is left with 1047, not 1049: 1049 also restores the
/// cursor saved when the selector opened, and some terminals, such as tmux,
/// restore it even on the normal screen. The exit line would then overwrite
/// the shell's output.
const RESET: &str = concat!(
    "\x1b[0m",
    "\x1b[?25h",
    "\x1b[?1047l",
    "\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1006l",
    "\x1b[?2004l",
    "\x1b[?1l\x1b>",
    "\x1b(B",
);

const HINT: &str = "Enter: back to Nook · q, Esc, Ctrl+C or Ctrl+D: quit";

#[derive(Debug, PartialEq, Eq)]
pub enum Next {
    Selector,
    Quit,
}

/// The line saying how the entry ended, and whether that was a success.
fn outcome(profile: &str, instance: &str, result: &Result<i32>) -> (String, bool) {
    match result {
        Ok(0) => (
            format!("Shell in {profile} {instance} exited (status 0)."),
            true,
        ),
        Ok(code) => (
            format!("Shell in {profile} {instance} exited with status {code}."),
            false,
        ),
        Err(error) => (
            format!("Could not enter {profile} {instance}: {error}"),
            false,
        ),
    }
}

fn next(key: event::KeyEvent) -> Option<Next> {
    if key.kind != KeyEventKind::Press {
        return None;
    }
    let control = key.modifiers.contains(KeyModifiers::CONTROL);
    match key.code {
        KeyCode::Enter => Some(Next::Selector),
        KeyCode::Char('q') | KeyCode::Esc => Some(Next::Quit),
        KeyCode::Char('c' | 'd') if control => Some(Next::Quit),
        _ => None,
    }
}

/// Below the entry's own output, which stays in the scrollback: reset the
/// terminal, say how the entry ended and wait for Enter or a quitting key.
pub fn show(profile: &str, instance: &str, result: &Result<i32>) -> Result<Next> {
    let (line, success) = outcome(profile, instance, result);
    let line = if success { line.green() } else { line.red() };
    let mut output = io::stdout().lock();
    write!(output, "{RESET}\r\n{line}\r\n{}", HINT.dim())?;
    output.flush()?;
    terminal::enable_raw_mode()?;
    let chosen = loop {
        match event::read() {
            Ok(Event::Key(key)) => {
                if let Some(chosen) = next(key) {
                    break Ok(chosen);
                }
            }
            Ok(_) => (),
            Err(error) => break Err(error),
        }
    };
    terminal::disable_raw_mode()?;
    write!(output, "\r\n")?;
    output.flush()?;
    Ok(chosen?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::KeyEvent;

    #[test]
    fn the_reset_leaves_the_alternate_screen_without_moving_the_cursor() {
        assert!(RESET.contains("\x1b[?1047l"));
        assert!(!RESET.contains("\x1b[?1049"), "{RESET:?}");
    }

    #[test]
    fn the_outcome_names_the_instance_and_how_it_ended() {
        assert_eq!(
            outcome("dev", "n-example", &Ok(0)),
            ("Shell in dev n-example exited (status 0).".into(), true)
        );
        assert_eq!(
            outcome("dev", "main", &Ok(3)),
            ("Shell in dev main exited with status 3.".into(), false)
        );
        assert_eq!(
            outcome("dev", "e-1", &Err("instance is not running".into())),
            (
                "Could not enter dev e-1: instance is not running".into(),
                false
            )
        );
    }

    #[test]
    fn enter_returns_and_the_usual_leaving_keys_quit() {
        let key = |code, modifiers| next(KeyEvent::new(code, modifiers));
        assert_eq!(
            key(KeyCode::Enter, KeyModifiers::NONE),
            Some(Next::Selector)
        );
        for (code, modifiers) in [
            (KeyCode::Char('q'), KeyModifiers::NONE),
            (KeyCode::Esc, KeyModifiers::NONE),
            (KeyCode::Char('c'), KeyModifiers::CONTROL),
            (KeyCode::Char('d'), KeyModifiers::CONTROL),
        ] {
            assert_eq!(key(code, modifiers), Some(Next::Quit), "{code:?}");
        }
        for (code, modifiers) in [
            (KeyCode::Char('c'), KeyModifiers::NONE),
            (KeyCode::Char('d'), KeyModifiers::NONE),
            (KeyCode::Char(' '), KeyModifiers::NONE),
        ] {
            assert_eq!(key(code, modifiers), None, "{code:?}");
        }
    }
}
