//! Program resume (OSC 7577): tell the terminal how to bring a session back
//! after the terminal restarts, and `nk resume`, the command it runs then.
//!
//! The command line terminals save is an interface that must keep working:
//! `nk resume -v<N>` names the version of everything after it, each version
//! has its own parser below, and a version once released is never changed.

use base64::{Engine, engine::general_purpose::STANDARD as BASE64};
use clap::Parser;
use sha2::{Digest, Sha256};
use signal_hook::consts::signal::{SIGHUP, SIGKILL, SIGTERM};
use std::{
    io::{self, IsTerminal, Write},
    os::unix::process::ExitStatusExt,
    process::ExitStatus,
    time::{SystemTime, UNIX_EPOCH},
};

/// The shortest report every terminal must accept, in bytes, sequence
/// included. A longer command is cleared rather than left half-registered.
const REPORT_LIMIT: usize = 2048;

/// The most `argv` elements every terminal must accept.
const ARGUMENT_LIMIT: usize = 64;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Directory {
    Home,
    Strict(String),
    Preferred(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Session {
    pub profile: String,
    pub instance: String,
    pub directory: Directory,
}

impl Session {
    /// Keep the v1 grammar separate from the shell session it describes.
    pub fn parse_v1(arguments: &[String]) -> Result<Self, clap::Error> {
        #[derive(Parser)]
        #[command(name = "nk resume -v1", disable_version_flag = true)]
        struct V1 {
            profile: String,
            #[arg(value_parser = crate::parse_instance)]
            instance: String,
            #[arg(long, value_name = "DIR", value_parser = parse_directory)]
            cwd: Option<String>,
            #[arg(long, value_name = "DIR", value_parser = parse_directory)]
            #[arg(conflicts_with = "cwd")]
            prefer_cwd: Option<String>,
        }
        let args = V1::try_parse_from(
            std::iter::once("nk resume -v1").chain(arguments.iter().map(String::as_str)),
        )?;
        let directory = match (args.cwd, args.prefer_cwd) {
            (Some(path), _) => Directory::Strict(path),
            (_, Some(path)) => Directory::Preferred(path),
            _ => Directory::Home,
        };
        Ok(Self {
            profile: args.profile,
            instance: args.instance,
            directory,
        })
    }

    /// The arguments after `-v1` that bring this shell back.
    fn arguments(&self) -> Vec<String> {
        let mut arguments = vec![self.profile.clone(), self.instance.clone()];
        match &self.directory {
            Directory::Home => {}
            Directory::Strict(path) => arguments.extend(["--cwd".to_owned(), path.clone()]),
            Directory::Preferred(path) => {
                arguments.extend(["--prefer-cwd".to_owned(), path.clone()])
            }
        }
        arguments
    }
}

fn parse_directory(value: &str) -> std::result::Result<String, String> {
    nook::entry_directory::valid_guest_path(std::path::Path::new(value))
        .map(str::to_owned)
        .ok_or_else(|| "use an absolute guest path without `..` or control characters".into())
}

/// Registration and restore both require an interactive terminal.
pub fn interactive() -> bool {
    io::stdin().is_terminal() && io::stdout().is_terminal()
}

/// Keep the token on the host. A terminal closing can kill nk before it
/// returns from entry, so withdrawal must be explicit.
pub struct Registration {
    token: String,
    instance: String,
}

pub fn register(session: Session) -> Option<Registration> {
    if !interactive() {
        return None;
    }
    let token = std::env::var("OSC7577_TOKEN")
        .ok()
        .filter(|t| valid_token(t))?;
    let mut argv = vec!["nk".to_owned(), "resume".to_owned(), "-v1".to_owned()];
    argv.extend(session.arguments());
    send(&bounded_report(std::process::id(), now(), &argv, &token));
    Some(Registration {
        token,
        instance: session.instance,
    })
}

impl Registration {
    pub fn finish(self, exit: &io::Result<ExitStatus>, running: bool) {
        let ended = exit.as_ref().map_or(true, ended_by_user);
        if forget(&self.instance, ended, running) {
            send(&report(std::process::id(), now(), None, &self.token));
        }
    }
}

/// Whether an entry ended because the user ended it, so the terminal should
/// forget it. The protocol forbids `clear` after SIGHUP, SIGTERM or the loss
/// of the terminal: such a signal ends the session, directly or as the entry
/// helper's 128 plus its number, and the session should come back. A stopped
/// instance ends it with 0; the caller checks that the instance still runs.
fn ended_by_user(status: &ExitStatus) -> bool {
    let killed = [SIGHUP, SIGTERM, SIGKILL];
    let signal = status
        .signal()
        .or_else(|| status.code().and_then(|code| code.checked_sub(128)));
    !signal.is_some_and(|signal| killed.contains(&signal))
}

/// Whether the terminal should forget a session that has ended. While its
/// instance runs, only when the user ended it. A stopped main or named
/// instance starts again on `nk resume`, so its session stays; a stopped
/// ephemeral instance is gone, and `nk resume` would refuse it.
fn forget(instance: &str, ended_by_user: bool, running: bool) -> bool {
    if running {
        ended_by_user
    } else {
        instance.starts_with("e-")
    }
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |time| time.as_secs())
}

// Best effort: whether the terminal stores the report never changes what
// `nk` does.
fn send(sequence: &str) {
    let mut output = io::stdout();
    let _ = output.write_all(sequence.as_bytes());
    let _ = output.flush();
}

/// The protocol's token: 22 to 64 of `[A-Za-z0-9_-]`.
fn valid_token(token: &str) -> bool {
    (22..=64).contains(&token.len())
        && token
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

/// `ESC ] 7577 ; pid=…:time=…:argv=…|clear=1:mac=… ESC \`
fn report(pid: u32, time: u64, argv: Option<&[String]>, token: &str) -> String {
    let mut body = format!("pid={pid}:time={time}");
    match argv {
        Some(argv) => {
            let encoded: Vec<String> = argv.iter().map(|part| BASE64.encode(part)).collect();
            body.push_str(":argv=");
            body.push_str(&encoded.join(","));
        }
        None => body.push_str(":clear=1"),
    }
    let mac = mac(&body, token);
    format!("\x1b]7577;{body}:mac={mac}\x1b\\")
}

/// A report the terminal must accept: a command it could reject, because it
/// is too long, has more than 64 arguments or an argument with a control
/// character (U+0000 to U+001F, U+007F, U+0080 to U+009F), clears the record
/// instead of leaving an older one in place.
fn bounded_report(pid: u32, time: u64, argv: &[String], token: &str) -> String {
    let reportable = argv.len() <= ARGUMENT_LIMIT
        && !argv
            .iter()
            .any(|argument| argument.chars().any(char::is_control));
    let sequence = report(pid, time, Some(argv), token);
    if reportable && sequence.len() <= REPORT_LIMIT {
        sequence
    } else {
        report(pid, time, None, token)
    }
}

/// SHA-256 over the body before `:mac=`, a colon and the token, in lowercase
/// hex. Plain SHA-256, not an HMAC, as the protocol defines it.
fn mac(body: &str, token: &str) -> String {
    let digest = Sha256::digest(format!("{body}:{token}").as_bytes());
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn arguments(text: &[&str]) -> Vec<String> {
        text.iter().map(|&part| part.to_owned()).collect()
    }

    #[test]
    fn reports_match_the_protocol_test_vectors() {
        // The protocol's own vectors (rev 0.6), with its test token.
        let token = "dummy-token-replace-me";
        let clear = "pid=74877:time=1795543200:clear=1";
        let clear_mac = "c30603369f98fef581a4098be889175b0c74f0641e49f8b25f4326cb38f97c93";
        assert_eq!(mac(clear, token), clear_mac);
        assert_eq!(
            report(74877, 1795543200, None, token),
            format!("\x1b]7577;{clear}:mac={clear_mac}\x1b\\")
        );
        let argv = arguments(&[
            "nvim",
            "-S",
            "/home/user/.local/state/nvim/sessions/8f2c1d.vim",
        ]);
        let body = "pid=74877:time=1795543200:argv=bnZpbQ==,LVM=,\
                    L2hvbWUvdXNlci8ubG9jYWwvc3RhdGUvbnZpbS9zZXNzaW9ucy84ZjJjMWQudmlt";
        let argv_mac = "9dbb99bfb856749a87563839d7ce9062818d78cf25909db93f309e0cd3b1909b";
        assert_eq!(mac(body, token), argv_mac);
        assert_eq!(
            report(74877, 1795543200, Some(&argv), token),
            format!("\x1b]7577;{body}:mac={argv_mac}\x1b\\")
        );
    }

    #[test]
    fn reports_encode_each_argument() {
        let argv = arguments(&["nk", "resume", "-v1", "dev", "main", "--", "a b", ""]);
        let sequence = report(7, 9, Some(&argv), "abcdefghijklmnopqrstuv");
        let body = sequence
            .strip_prefix("\x1b]7577;")
            .and_then(|rest| rest.strip_suffix("\x1b\\"))
            .unwrap();
        let (signed, mac_text) = body.rsplit_once(":mac=").unwrap();
        assert_eq!(
            signed,
            "pid=7:time=9:argv=bms=,cmVzdW1l,LXYx,ZGV2,bWFpbg==,LS0=,YSBi,"
        );
        assert_eq!(mac_text, mac(signed, "abcdefghijklmnopqrstuv"));
        assert_eq!(mac_text.len(), 64);
    }

    #[test]
    fn a_command_too_long_to_report_clears_the_record() {
        let token = "abcdefghijklmnopqrstuv";
        let short = arguments(&["nk", "resume", "-v1", "dev", "main"]);
        assert_eq!(
            bounded_report(1, 2, &short, token),
            report(1, 2, Some(&short), token)
        );
        let clear = report(1, 2, None, token);
        let long = vec!["x".repeat(1500)];
        assert_eq!(bounded_report(1, 2, &long, token), clear);
        // As many arguments as every terminal accepts, and one more.
        let most = vec!["x".to_owned(); 64];
        assert_eq!(
            bounded_report(1, 2, &most, token),
            report(1, 2, Some(&most), token)
        );
        let too_many = vec!["x".to_owned(); 65];
        assert_eq!(bounded_report(1, 2, &too_many, token), clear);
        // A control character anywhere, not only in the program.
        for control in ["\n", "\t", "\u{7f}", "\u{85}", "\u{9f}"] {
            let argv = arguments(&["bash", "-c", &format!("echo a{control}echo b")]);
            assert_eq!(bounded_report(1, 2, &argv, token), clear, "{control:?}");
        }
    }

    #[test]
    fn v1_reads_back_what_it_reports() {
        for (args, directory) in [
            (vec!["dev", "main"], Directory::Home),
            (
                vec!["dev", "n-work", "--cwd", "/src"],
                Directory::Strict("/src".into()),
            ),
            (
                vec!["dev", "main", "--prefer-cwd", "/my project"],
                Directory::Preferred("/my project".into()),
            ),
        ] {
            let args = arguments(&args);
            let session = Session::parse_v1(&args).unwrap();
            assert_eq!(session.directory, directory);
            assert_eq!(session.arguments(), args);
        }
    }

    #[test]
    fn v1_refuses_what_it_does_not_define() {
        for refused in [
            &["dev"][..],
            &["dev", "other"],
            &["dev", "main", "--cwd", "relative"],
            &["dev", "main", "--cwd", "~"],
            &["dev", "main", "--cwd", "~/src"],
            &["dev", "main", "--cwd", "/a/../b"],
            &["dev", "main", "--prefer-cwd", "relative"],
            &["dev", "main", "--prefer-cwd", "/a", "--cwd", "/b"],
            &["dev", "main", "--prefer-cwd", "/a", "--", "vim"],
            &["dev", "--name", "work"],
            &["dev", "--instance", "main"],
            &["dev", "main", "--no-cwd"],
            &["dev", "main", "--", "vim"],
            &["dev", "main", "--cwd", "/etc", "--", "bash", "-c", "pwd"],
            &["dev", "main", "extra"],
        ] {
            assert!(
                Session::parse_v1(&arguments(refused)).is_err(),
                "{refused:?}"
            );
        }
    }

    #[test]
    fn signals_that_end_a_session_keep_its_record() {
        // A wait status: exit code in the high byte, or the signal number.
        let exited = |code: i32| ExitStatus::from_raw(code << 8);
        for code in [0, 1, 2, 127, 130, 131] {
            assert!(ended_by_user(&exited(code)), "exit {code}");
        }
        for code in [129, 137, 143] {
            assert!(!ended_by_user(&exited(code)), "exit {code}");
        }
        assert!(!ended_by_user(&ExitStatus::from_raw(SIGHUP)));
        assert!(!ended_by_user(&ExitStatus::from_raw(SIGTERM)));
        assert!(!ended_by_user(&ExitStatus::from_raw(SIGKILL)));
        let interrupted = signal_hook::consts::signal::SIGINT;
        assert!(ended_by_user(&ExitStatus::from_raw(interrupted)));
    }

    #[test]
    fn only_sessions_that_cannot_come_back_are_forgotten() {
        for instance in ["main", "n-work", "e-0123456789abcdef"] {
            assert!(forget(instance, true, true), "{instance}");
            assert!(!forget(instance, false, true), "{instance}");
        }
        for ended_by_user in [true, false] {
            assert!(!forget("main", ended_by_user, false));
            assert!(!forget("n-work", ended_by_user, false));
            assert!(forget("e-0123456789abcdef", ended_by_user, false));
        }
    }

    #[test]
    fn tokens_follow_the_protocol() {
        assert!(valid_token("abcdefghijklmnopqrstuv"));
        assert!(valid_token(&"A_-9".repeat(16)));
        assert!(!valid_token("abcdefghijklmnopqrstu"));
        assert!(!valid_token(&"a".repeat(65)));
        assert!(!valid_token("abcdefghijklmnopqrstu="));
    }
}
