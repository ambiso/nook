//! Program status reports (OSC 7501): tell the terminal what `nk` is doing,
//! so a terminal that tracks many programs can show a tab as busy or failed.
//! Terminals that do not implement the protocol ignore the unknown OSC.

use base64::{Engine, engine::general_purpose::STANDARD as BASE64};
use std::io::{self, IsTerminal, Write};

/// The most decoded bytes the protocol allows in `msg`.
const MESSAGE_LIMIT: usize = 2048;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Working,
    Error,
    Clear,
}

impl State {
    fn as_str(self) -> &'static str {
        match self {
            Self::Working => "working",
            Self::Error => "error",
            Self::Clear => "clear",
        }
    }
}

/// The record `nk` keeps for one instance: `nook/<profile>/<instance>`, or
/// `nook/<profile>/ephemeral` for every ephemeral instance.
pub struct Record {
    id: Option<String>,
}

impl Record {
    pub fn new(profile: &str, instance: &str) -> Self {
        // Each ephemeral launch gets a new random instance id. An error record
        // stays until the same id is reported again, so one id per ephemeral
        // instance would leave a failed launch's error behind for good.
        let instance = if instance.starts_with("e-") {
            "ephemeral"
        } else {
            instance
        };
        let id = format!("nook/{profile}/{instance}");
        Self {
            id: valid_id(&id).then_some(id),
        }
    }

    pub fn working(&self, message: &str) {
        self.send(State::Working, Some(message));
    }

    pub fn error(&self, message: &str) {
        self.send(State::Error, Some(message));
    }

    pub fn clear(&self) {
        self.send(State::Clear, None);
    }

    // Best effort: a report never changes what `nk` does, so write errors are
    // ignored, and nothing is written unless stdout is the terminal itself.
    fn send(&self, state: State, message: Option<&str>) {
        let Some(id) = &self.id else { return };
        let mut output = io::stdout();
        if !output.is_terminal() {
            return;
        }
        let _ = output.write_all(report(state, id, message).as_bytes());
        let _ = output.flush();
    }
}

/// `ESC ] 7501 ; state=…:id=…:app=nook[:msg=…] ESC \`
pub fn report(state: State, id: &str, message: Option<&str>) -> String {
    let mut body = format!("state={}:id={id}", state.as_str());
    if state != State::Clear {
        body.push_str(":app=nook");
    }
    if let Some(message) = message {
        body.push_str(":msg=");
        body.push_str(&BASE64.encode(sanitized_message(message)));
    }
    format!("\x1b]7501;{body}\x1b\\")
}

/// The id grammar: up to 8 `/`-separated segments of `[A-Za-z0-9_.+-]{1,32}`,
/// at most 128 bytes in all.
fn valid_id(id: &str) -> bool {
    id.len() <= 128
        && id.split('/').count() <= 8
        && id.split('/').all(|segment| {
            (1..=32).contains(&segment.len())
                && segment
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"_.+-".contains(&byte))
        })
}

/// One line without control characters (terminals reject a report with any),
/// cut to the protocol's limit on a character boundary.
fn sanitized_message(message: &str) -> String {
    let mut text = String::new();
    for character in message.chars() {
        let character = if character.is_control() {
            ' '
        } else {
            character
        };
        if text.len() + character.len_utf8() > MESSAGE_LIMIT {
            break;
        }
        text.push(character);
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_follow_the_wire_format() {
        assert_eq!(
            report(State::Working, "nook/dev/main", Some("Starting dev main")),
            "\x1b]7501;state=working:id=nook/dev/main:app=nook:msg=U3RhcnRpbmcgZGV2IG1haW4=\x1b\\"
        );
        assert_eq!(
            report(State::Clear, "nook/dev/main", None),
            "\x1b]7501;state=clear:id=nook/dev/main\x1b\\"
        );
        assert_eq!(
            report(State::Error, "nook/dev/n-x", Some("boom")),
            "\x1b]7501;state=error:id=nook/dev/n-x:app=nook:msg=Ym9vbQ==\x1b\\"
        );
    }

    #[test]
    fn messages_lose_control_characters() {
        assert_eq!(
            sanitized_message("a\nb\x1b[31mc\u{9b}d\x7f"),
            "a b [31mc d "
        );
    }

    #[test]
    fn messages_are_cut_on_a_character_boundary() {
        let long = "ä".repeat(MESSAGE_LIMIT);
        let cut = sanitized_message(&long);
        assert_eq!(cut.len(), MESSAGE_LIMIT);
        let odd = format!("x{long}");
        assert_eq!(sanitized_message(&odd).len(), MESSAGE_LIMIT - 1);
    }

    #[test]
    fn ids_follow_the_grammar() {
        assert!(valid_id("nook/dev/main"));
        assert!(valid_id("nook/dev/e-0123abcd"));
        assert!(!valid_id("nook/dev main/main"));
        assert!(!valid_id("nook//main"));
        assert!(!valid_id(&format!("nook/{}/main", "a".repeat(33))));
        assert!(!valid_id("a/b/c/d/e/f/g/h/i"));
        assert!(Record::new("dev:x", "main").id.is_none());
    }

    #[test]
    fn ephemeral_instances_share_one_record() {
        assert_eq!(
            Record::new("dev", "e-0123456789abcdef").id.as_deref(),
            Some("nook/dev/ephemeral")
        );
        assert_eq!(
            Record::new("dev", "e-fedcba9876543210").id,
            Record::new("dev", "e-0123456789abcdef").id
        );
        assert_eq!(
            Record::new("dev", "n-project").id.as_deref(),
            Some("nook/dev/n-project")
        );
    }
}
