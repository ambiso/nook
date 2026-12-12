//! What `nk --stay` shows after leaving an instance entered from the selector:
//! how the entry ended, then a choice between the selector and quitting.

use crate::Result;
use crossterm::{
    event::{self, Event, KeyCode, KeyEventKind, KeyModifiers},
    style::Stylize,
    terminal,
};
use rustix::{
    event::{PollFd, PollFlags, Timespec, poll},
    io::{Errno, read},
};
use std::{
    io::{self, Write},
    os::fd::AsFd,
    time::{Duration, Instant},
};

/// Undo terminal modes a guest program may have left on, for example when it
/// crashed while drawing in red: attributes, cursor visibility, mouse
/// reporting, bracketed paste, application cursor and keypad keys, and the
/// line-drawing character set. The alternate screen is handled apart, see
/// [`LEAVE_ALTERNATE_SCREEN`].
const RESET: &str = concat!(
    "\x1b[0m",
    "\x1b[?25h",
    "\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1006l",
    "\x1b[?2004l",
    "\x1b[?1l\x1b>",
    "\x1b(B",
);

/// Asks whether the alternate screen is on (DECRQM for mode 1049), then for
/// the device attributes (DA1). A DA1 reply ends the wait even on terminals
/// that ignore the first question, such as zellij.
const QUERY: &str = "\x1b[?1049$p\x1b[c";

/// Leaves the alternate screen and restores the cursor saved on entering it.
///
/// Sent only when the terminal doesn't say the alternate screen is off. On
/// the normal screen, tmux restores the cursor that the selector's 1049 saved
/// on opening, and the exit line would overwrite the shell's output. Leaving
/// with 1047 instead keeps the cursor where a crashed program left it in tmux,
/// and zellij ignores 1047 entirely.
const LEAVE_ALTERNATE_SCREEN: &str = "\x1b[?1049l";

/// How long to wait for the replies to [`QUERY`] from a terminal that answers
/// neither question.
const QUERY_TIMEOUT: Duration = Duration::from_millis(300);

/// The most reply bytes to read; anything longer isn't an answer to [`QUERY`].
const QUERY_LIMIT: usize = 256;

/// What the terminal said about the alternate screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AlternateScreen {
    On,
    Off,
    Unknown,
}

/// Read the replies to [`QUERY`] so far: `None` until the DA1 reply has
/// arrived, then what the DECRQM reply before it said, if there was one.
fn alternate_screen(replies: &[u8]) -> Option<AlternateScreen> {
    let mut state = AlternateScreen::Unknown;
    let mut rest = replies;
    while let Some(start) = rest.windows(3).position(|window| window == b"\x1b[?") {
        let sequence = &rest[start + 3..];
        let end = sequence
            .iter()
            .position(|byte| !(byte.is_ascii_digit() || *byte == b';' || *byte == b'$'))?;
        let parameters = &sequence[..end];
        match sequence[end] {
            b'y' => {
                if let Some(value) = parameters
                    .strip_prefix(b"1049;")
                    .and_then(|value| value.strip_suffix(b"$"))
                {
                    state = match value {
                        b"1" | b"3" => AlternateScreen::On,
                        b"2" | b"4" => AlternateScreen::Off,
                        _ => AlternateScreen::Unknown,
                    };
                }
            }
            b'c' => return Some(state),
            _ => (),
        }
        rest = &sequence[end + 1..];
    }
    None
}

/// Send [`QUERY`] and wait for its replies, with the terminal in raw mode.
fn ask_alternate_screen(output: &mut impl Write) -> io::Result<AlternateScreen> {
    write!(output, "{QUERY}")?;
    output.flush()?;
    let input = io::stdin();
    let input = input.as_fd();
    let deadline = Instant::now() + QUERY_TIMEOUT;
    let mut replies = [0; QUERY_LIMIT];
    let mut used = 0;
    while used < replies.len() {
        let Some(left) = deadline.checked_duration_since(Instant::now()) else {
            break;
        };
        let Ok(timeout) = Timespec::try_from(left) else {
            break;
        };
        match poll(&mut [PollFd::new(&input, PollFlags::IN)], Some(&timeout)) {
            Ok(0) => break,
            Ok(_) => (),
            Err(Errno::INTR) => continue,
            Err(error) => return Err(error.into()),
        }
        match read(input, &mut replies[used..]) {
            Ok(0) => break,
            Ok(count) => {
                used += count;
                if let Some(state) = alternate_screen(&replies[..used]) {
                    return Ok(state);
                }
            }
            Err(Errno::INTR | Errno::AGAIN) => (),
            Err(error) => return Err(error.into()),
        }
    }
    Ok(AlternateScreen::Unknown)
}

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
    write!(output, "{RESET}")?;
    terminal::enable_raw_mode()?;
    let chosen = (|| -> Result<Next> {
        let leave = match ask_alternate_screen(&mut output)? {
            AlternateScreen::Off => "",
            AlternateScreen::On | AlternateScreen::Unknown => LEAVE_ALTERNATE_SCREEN,
        };
        write!(output, "{leave}\r\n{line}\r\n{}", HINT.dim())?;
        output.flush()?;
        loop {
            if let Event::Key(key) = event::read()?
                && let Some(chosen) = next(key)
            {
                return Ok(chosen);
            }
        }
    })();
    terminal::disable_raw_mode()?;
    writeln!(output)?;
    output.flush()?;
    chosen
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::KeyEvent;

    #[test]
    fn the_reset_leaves_the_alternate_screen_only_when_asked() {
        assert!(!RESET.contains("\x1b[?1049"), "{RESET:?}");
        assert!(!RESET.contains("\x1b[?1047"), "{RESET:?}");
        assert_eq!(LEAVE_ALTERNATE_SCREEN, "\x1b[?1049l");
    }

    #[test]
    fn the_device_attributes_end_the_replies() {
        use AlternateScreen::*;
        // tmux, on the normal screen and on a crashed program's alternate screen
        assert_eq!(alternate_screen(b"\x1b[?1049;2$y\x1b[?62;22c"), Some(Off));
        assert_eq!(alternate_screen(b"\x1b[?1049;1$y\x1b[?62;22c"), Some(On));
        assert_eq!(alternate_screen(b"\x1b[?1049;4$y\x1b[?1;2c"), Some(Off));
        assert_eq!(alternate_screen(b"\x1b[?1049;3$y\x1b[?1;2c"), Some(On));
        // zellij answers only DA1; 0 means the mode is unknown
        assert_eq!(alternate_screen(b"\x1b[?62c"), Some(Unknown));
        assert_eq!(alternate_screen(b"\x1b[?1049;0$y\x1b[?62c"), Some(Unknown));
        // keys typed meanwhile are skipped
        assert_eq!(alternate_screen(b"q\x1b[?1049;2$y\r\x1b[?6c"), Some(Off));
        // until DA1 has arrived, the answer is open
        assert_eq!(alternate_screen(b""), None);
        assert_eq!(alternate_screen(b"\x1b[?1049;2$y"), None);
        assert_eq!(alternate_screen(b"\x1b[?1049;2$y\x1b[?62"), None);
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
