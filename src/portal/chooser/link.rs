//! Open links in the guest's own application, on the host, or where a dialog says.
use super::{Choice, Message, Peer, Request, Result, TIMEOUT, log, response};
use nook::directory_completion::is_unsafe_to_show;
use std::{
    env,
    ffi::OsString,
    fmt::Write as _,
    hash::{BuildHasher, RandomState},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

// A guest application can hand its link back to the portal, directly or
// through xdg-open. Without a dialog in between that would never end.
const REPEATS: usize = 10;
const REPEAT_TIME: Duration = Duration::from_secs(30);

pub(super) struct Links {
    opener: OsString,
    ask: Option<OsString>,
    hasher: RandomState,
    recent: Vec<(Instant, u64)>,
}

pub(super) struct Link {
    opener: OsString,
    ask: Option<OsString>,
    uri: String,
    scheme: String,
    activation_token: Option<String>,
    repeated: bool,
}

struct Application {
    entry: String,
    name: String,
}

impl Application {
    /// Where the dialog remembers the choice for this application. The file
    /// name stays the same when an update moves the entry. On its own in a
    /// directory, it is always a valid name.
    fn marker(&self) -> Option<PathBuf> {
        Some(Path::new("nook-link-host").join(Path::new(&self.entry).file_name()?))
    }
}

fn valid(scheme: &str) -> Option<String> {
    let valid = scheme.starts_with(|c: char| c.is_ascii_alphabetic())
        && scheme
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"+-.".contains(&b));
    valid
        .then(|| scheme.to_ascii_lowercase())
        .filter(|scheme| scheme != "file")
}

impl Links {
    pub fn from_env() -> Option<Self> {
        Some(Self {
            opener: env::var_os("NOOK_LINK_OPENER")?,
            ask: env::var_os("NOOK_ASK_LINK"),
            hasher: RandomState::new(),
            recent: Vec::new(),
        })
    }

    pub fn link(&mut self, uri: String, activation_token: Option<String>) -> Option<Link> {
        let mut link = self.scheme(uri.split_once(':')?.0)?;
        link.repeated = self.ask.is_none() && self.repeated(&uri, Instant::now());
        link.uri = uri;
        link.activation_token = activation_token;
        Some(link)
    }

    /// Only the host's portal judges invalid schemes, and `file`, which it
    /// refuses in favour of OpenFile.
    pub fn scheme(&self, scheme: &str) -> Option<Link> {
        Some(Link {
            opener: self.opener.clone(),
            ask: self.ask.clone(),
            uri: String::new(),
            scheme: valid(scheme)?,
            activation_token: None,
            repeated: false,
        })
    }

    fn repeated(&mut self, uri: &str, now: Instant) -> bool {
        let link = self.hasher.hash_one(uri);
        self.recent
            .retain(|(opened, _)| now.duration_since(*opened) < REPEAT_TIME);
        let repeated = self.recent.iter().filter(|(_, l)| *l == link).count() >= REPEATS;
        if !repeated {
            self.recent.push((now, link));
        }
        repeated
    }
}

impl Request {
    pub(super) fn open_link(&self, link: &Link) -> Result<Option<Message>> {
        let application = if link.repeated {
            Err(format!("the same link came back {REPEATS} times").into())
        } else {
            self.application(link)
        };
        if self.cancelled() {
            return Ok(None);
        }
        match &application {
            Ok(Some(_)) => {}
            Ok(None) => log(format!("no guest application for {} links", link.scheme)),
            Err(error) => log(format!("{} link: {error}", link.scheme)),
        }
        let application = application.unwrap_or_default();
        let choice = match &link.ask {
            Some(program) => {
                let name = application.as_ref().map_or("", |a| &a.name);
                let marker = application.as_ref().and_then(Application::marker);
                self.dialog(
                    program,
                    "link",
                    marker.as_deref(),
                    Some((&display(&link.uri), name)),
                )
                .unwrap_or_else(|error| {
                    log(format!(
                        "could not ask where to open a link: {error}, trying host"
                    ));
                    Choice::Host
                })
            }
            None => Choice::Guest,
        };
        match choice {
            Choice::Cancel => return Ok(Some(response(1)?)),
            Choice::Host => return self.host(),
            Choice::Guest => {}
        }
        if let Some(application) = application {
            match self.launch(link, &application) {
                Ok(true) => return Ok(Some(response(0)?)),
                Ok(false) => return Ok(None),
                Err(error) => log(format!("{}: {error}, trying host", application.entry)),
            }
        }
        self.host()
    }

    /// Whether the guest or else the host can open links with this scheme.
    pub(super) fn scheme_supported(&self, link: &Link) -> Result<bool> {
        match self.application(link) {
            Ok(Some(_)) => return Ok(true),
            Ok(None) => {}
            Err(error) => log(format!("{} link: {error}", link.scheme)),
        }
        Ok(Peer::connect(&self.host)?
            .upstream
            .send_with_reply_and_block(self.host_call()?, TIMEOUT)?
            .read1()?)
    }

    fn application(&self, link: &Link) -> Result<Option<Application>> {
        let mut command = Command::new(&link.opener);
        command.args(["find", &link.scheme]);
        let Some(output) = self.output(command.stdout(Stdio::piped()))? else {
            return Ok(None);
        };
        if !output.status.success() {
            return Err(format!("lookup failed: {}", output.status).into());
        }
        if output.stdout.is_empty() {
            return Ok(None);
        }
        let mut fields = output.stdout.split(|byte| *byte == 0);
        let (Some(entry), Some(name)) = (fields.next(), fields.next()) else {
            return Err("invalid lookup result".into());
        };
        let entry = String::from_utf8(entry.to_vec())?;
        if !entry.starts_with('/') {
            return Err("invalid lookup result".into());
        }
        Ok(Some(Application {
            entry,
            name: label(&String::from_utf8_lossy(name)),
        }))
    }

    /// Start the application. False if the request was closed first.
    fn launch(&self, link: &Link, application: &Application) -> Result<bool> {
        let mut command = Command::new(&link.opener);
        // The application may keep these streams, so they must not be pipes.
        command
            .args(["open", &application.entry, &link.uri])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .env_remove("XDG_ACTIVATION_TOKEN");
        if let Some(token) = &link.activation_token {
            command.env("XDG_ACTIVATION_TOKEN", token);
        }
        match self.output(&mut command)? {
            None => Ok(false),
            Some(output) if output.status.success() => Ok(true),
            Some(output) => Err(format!("launch failed: {}", output.status).into()),
        }
    }
}

fn head(text: &str, limit: usize) -> String {
    match text.get(..limit) {
        Some(start) if start.len() < text.len() => format!("{start}…"),
        _ => text.into(),
    }
}

/// The link as the dialog shows it. Links are ASCII, so percent-encoding the
/// rest keeps control characters, text direction and lookalikes harmless.
/// A long link keeps its host, and the end of a long host, which is what
/// identifies a site.
fn display(uri: &str) -> String {
    const LIMIT: usize = 240;
    let mut text = String::with_capacity(uri.len());
    for byte in uri.bytes() {
        if byte.is_ascii_graphic() {
            text.push(byte.into());
        } else {
            let _ = write!(text, "%{byte:02X}");
        }
    }
    let Some((scheme, rest)) = text.split_once(':').filter(|_| text.len() > LIMIT) else {
        return text;
    };
    // Browsers accept any number of slashes and backslashes here.
    let start = rest.trim_start_matches(['/', '\\']);
    let slashes = &rest[..rest.len() - start.len()];
    let (authority, path) =
        start.split_at(start.find(['/', '\\', '?', '#']).unwrap_or(start.len()));
    let mut shown = format!("{}:{}", head(scheme, 30), head(slashes, 2));
    let host = match authority.rsplit_once('@') {
        Some((user, host)) => {
            shown += &head(user, 20);
            shown.push('@');
            host
        }
        None => authority,
    };
    if host.len() > 100 {
        shown.push('…');
    }
    shown += &host[host.len().saturating_sub(100)..];
    let left = LIMIT.saturating_sub(shown.len());
    shown + &head(path, left)
}

/// An application name for a button: one short line that shows as itself.
fn label(name: &str) -> String {
    let mut visible = name.chars().filter(|c| !is_unsafe_to_show(*c));
    let mut label: String = visible.by_ref().take(20).collect();
    if visible.next().is_some() {
        label.push('…');
    }
    // The dialog takes an empty name for no application.
    if label.is_empty() {
        label.push('?');
    }
    label
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_valid_schemes_are_looked_up() {
        assert_eq!(valid("HTTPS").as_deref(), Some("https"));
        assert_eq!(valid("web+a.b-1").as_deref(), Some("web+a.b-1"));
        for scheme in ["", "--help", "a/b", "é", "File"] {
            assert_eq!(valid(scheme), None, "{scheme}");
        }
    }

    #[test]
    fn a_returning_link_is_stopped() {
        let mut links = Links {
            opener: "opener".into(),
            ask: None,
            hasher: RandomState::new(),
            recent: Vec::new(),
        };
        let now = Instant::now();
        for _ in 0..REPEATS {
            assert!(!links.repeated("https://example.org", now));
        }
        assert!(links.repeated("https://example.org", now));
        assert!(!links.repeated("https://example.org/other", now));
        assert!(!links.repeated("https://example.org", now + REPEAT_TIME));
    }

    #[test]
    fn shown_links_are_plain_and_keep_the_host() {
        assert_eq!(
            display("https://example.org/a?b=<b>&c"),
            "https://example.org/a?b=<b>&c"
        );
        assert_eq!(
            display("https://example.org/\u{202e}gpj\n\u{e9}"),
            "https://example.org/%E2%80%AEgpj%0A%C3%A9"
        );
        let exact = format!("https://example.org/{}", "a".repeat(220));
        assert_eq!(display(&exact), exact);
        let long = "a".repeat(100_000);
        for (uri, expected) in [
            (
                format!("https://example.org/{long}"),
                "https://example.org/aaa",
            ),
            (
                format!("https://bank.example{long}@evil.example/x"),
                "…@evil.example/x",
            ),
            (
                format!("https://bank.example.{long}.evil.example/x"),
                "aaa.evil.example/x",
            ),
            (
                format!("https://{}evil.example/x", "/\\".repeat(500)),
                "https://…evil.example/x",
            ),
            (
                format!("https://evil.example\\@bank.example/{long}"),
                "https://evil.example\\@bank",
            ),
            (format!("{long}://example.org/"), "…://example.org/"),
            (
                format!("mailto:me@example.org?body={long}"),
                "mailto:me@example.org?body=aaa",
            ),
        ] {
            let shown = display(&uri);
            assert!(shown.contains(expected), "{shown}");
            assert!(shown.chars().count() <= 250, "{shown}");
        }
    }

    #[test]
    fn application_names_are_short_and_visible() {
        assert_eq!(label("ブラウザ <b>\u{202e}\n"), "ブラウザ <b>");
        assert_eq!(label("\u{200b}"), "?");
        assert_eq!(label(&"é".repeat(21)), format!("{}…", "é".repeat(20)));
    }
}
