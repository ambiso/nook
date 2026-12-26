//! What a shell opened by `nk --stay` asks for when it exits. The request
//! travels through pipes: from the guest to the privileged helper as the
//! standard output of the shell's unit, and on to `nk` as the helper's own.
//! The guest is untrusted, and all it can choose is one of two fixed words;
//! anything else, or nothing, leads to the usual exit screen.

use rustix::fs::{OFlags, fcntl_getfl, fcntl_setfl};
use std::{
    io::{self, PipeReader, Read, Write},
    os::fd::AsFd,
    process::{Command, ExitStatus, Stdio},
};

/// The running profile's entry for a shell opened by `nk --stay`; missing if
/// its shell has no shortcuts.
pub const ENTRY: &str = "stayEntry";

/// Longer than every request, so that a longer text is never cut to one.
const REQUEST_LIMIT: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Next {
    /// Back to the selector.
    Selector,
    Quit,
}

impl Next {
    fn word(self) -> &'static str {
        match self {
            Self::Selector => "return",
            Self::Quit => "quit",
        }
    }
}

/// What the pipe holds now. The writer has exited by the time this is called,
/// so it never waits: another process may have kept the other end open.
pub(crate) fn requested(mut pipe: PipeReader) -> Option<Next> {
    fcntl_setfl(&pipe, fcntl_getfl(&pipe).ok()? | OFlags::NONBLOCK).ok()?;
    let mut request = [0; REQUEST_LIMIT];
    let length = pipe.read(&mut request).ok()?;
    [Next::Selector, Next::Quit]
        .into_iter()
        .find(|next| next.word().as_bytes() == &request[..length])
}

/// Pass a request on to `nk`, in the helper.
pub(crate) fn report(next: Option<Next>) -> io::Result<()> {
    let mut output = io::stdout();
    if let Some(next) = next {
        output.write_all(next.word().as_bytes())?;
    }
    output.flush()
}

/// Run the helper, in `nk`. The pipe takes the place of its standard output,
/// so it finds the terminal on its standard error.
pub fn enter(helper: &mut Command) -> io::Result<(ExitStatus, Option<Next>)> {
    let (reader, writer) = io::pipe()?;
    let terminal = io::stdout().as_fd().try_clone_to_owned()?;
    let status = helper
        .stdout(writer)
        .stderr(Stdio::from(terminal))
        .status()?;
    Ok((status, requested(reader)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(bytes: &[u8]) -> Option<Next> {
        let (reader, mut writer) = io::pipe().unwrap();
        writer.write_all(bytes).unwrap();
        // The writer stays open, as a process the guest left behind could
        // keep it.
        requested(reader)
    }

    #[test]
    fn only_the_two_requests_are_accepted() {
        assert_eq!(read(b"return"), Some(Next::Selector));
        assert_eq!(read(b"quit"), Some(Next::Quit));
        for other in [
            &b""[..],
            b"q",
            b"quit\n",
            b"quit\0",
            b"QUIT",
            b"returnquit",
            b"/etc/passwd",
            b"return\0\0\0\0\0\0\0\0\0\0",
            b"return\0\0\0\0\0\0\0\0\0\0\0",
            &[b'q'; 60000],
        ] {
            assert_eq!(read(other), None, "{other:?}");
        }
    }
}
