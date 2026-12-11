//! Tab completion in the entry-directory prompt, by asking the running guest.
//!
//! The prompt (`directory_prompt.rs`) owns the input; it hands Tab, the
//! arrows, Ctrl+R and each edit to a [`Completer`], which keeps the menu, the
//! session with the guest, and what the instance needs before it can answer.
//! How the guest is asked lives in `crate::completion_session`, over the
//! protocol in `nook::directory_completion`.

use crate::{Lifecycle, entry_directory::resolve};
use nook::directory_completion::is_unsafe_to_show;
use ratatui::{
    style::{Color, Modifier, Style},
    text::Line,
};
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};

/// What a completion session reports, without waiting.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum GuestEvent {
    /// The listing for the `question`-th question of the session, counting
    /// from 1. Cancelled questions get no event.
    Answer {
        question: u64,
        listing: std::result::Result<Vec<String>, String>,
    },
    /// The session is over; the reason explains why, if a question waits.
    Ended(String),
}

/// A completion session as the selector sees it.
pub(crate) trait Session {
    /// Ask about `directory`; returns which question of the session it is.
    fn ask(&mut self, directory: &Path) -> std::result::Result<u64, String>;
    /// The next answer or the end of the session, without waiting.
    fn next_event(&mut self) -> Option<GuestEvent>;
}

/// Why the selector cannot complete paths inside a guest; the first two say
/// what would fix it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Unavailable {
    Stopped,
    /// Running, but only a restart makes completion work, for this reason.
    NeedsRestart(String),
    Failed(String),
}

/// A session to the guest, or why there is none.
pub(super) type Connected = std::result::Result<Box<dyn Session>, Unavailable>;
/// A connection under way, asked each frame for its outcome without
/// waiting: `None` until it has one.
pub(super) type Connecting = Box<dyn FnMut() -> Option<Connected>>;
/// Starts connecting to the guest's completion bridge. Everything that may
/// wait (systemctl, the guest accepting) happens off the selector's thread.
pub(super) type Connect = Box<dyn Fn() -> Connecting>;

/// How a start or restart ended: a warning to show, or why it failed.
pub(super) type BroughtUp = std::result::Result<Option<String>, String>;
/// Starts or restarts the instance in the background; the receiver gets the
/// outcome once systemd is done.
pub(super) type Control = Box<dyn Fn(Lifecycle) -> mpsc::Receiver<BroughtUp>>;

/// Completion inside `choice`'s guest, through its completion bridge. Each
/// connection is made on a thread of its own, which gives up after the
/// connect timeout (`directory_completion::CONNECT_TIMEOUT`), or as soon as
/// the prompt no longer waits for it.
pub(super) fn guest_completion(profile: &crate::Profile, choice: &crate::Choice) -> Connect {
    let (profile, instance) = (profile.clone(), choice.instance.clone());
    Box::new(move || {
        let (sender, receiver) = mpsc::channel();
        let (profile, instance) = (profile.clone(), instance.clone());
        // The prompt holds this while it waits for the connection; the thread
        // only gets a `Weak` to it, so dropping the prompt (Esc) stops it.
        let wanted = Arc::new(());
        let weak = Arc::downgrade(&wanted);
        std::thread::spawn(move || {
            let _ = sender.send(crate::connect_completion(&profile, &instance, &weak));
        });
        Box::new(move || {
            let _wanted = &wanted;
            match receiver.try_recv() {
                Ok(connected) => {
                    Some(connected.map(|session| Box::new(session) as Box<dyn Session>))
                }
                Err(mpsc::TryRecvError::Empty) => None,
                Err(mpsc::TryRecvError::Disconnected) => Some(Err(Unavailable::Failed(
                    "Completion failed: connecting stopped without saying why.".into(),
                ))),
            }
        })
    })
}

/// Starts or restarts `choice`'s instance on a thread: systemctl waits until
/// it runs, and the prompt stays responsive meanwhile.
pub(super) fn instance_control(profile: &crate::Profile, choice: &crate::Choice) -> Control {
    let (profile, instance) = (profile.clone(), choice.instance.clone());
    Box::new(move |lifecycle| {
        let (sender, receiver) = mpsc::channel();
        let (profile, instance) = (profile.clone(), instance.clone());
        std::thread::spawn(move || {
            let _ = sender.send(crate::bring_up_quietly(&profile, &instance, lifecycle));
        });
        receiver
    })
}

/// How long Tab waits for the guest's answer once connected. Connecting has
/// a timeout of its own, longer since the instance may still be booting.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(10);
/// Candidates the menu shows at once; it scrolls to keep the selection.
const MENU_ROWS: usize = 6;

/// What Tab does with the entry-directory input: offer candidates at once, or
/// list a guest directory first.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Plan {
    Candidates(Vec<String>),
    List(Query),
}

/// A guest directory to list for completion, and how its names become whole
/// replacement values.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Query {
    pub(super) directory: PathBuf,
    typed_directory: String,
    prefix: String,
}

/// Plan the completion of `input`. Listing is a typing aid, never used when
/// the value is saved; `..` and `~user` are never sent to the guest.
pub(super) fn plan(guest_home: &Path, input: &str) -> Plan {
    if input == "~" {
        return Plan::Candidates(vec!["~/".into()]);
    }
    let (directory, prefix) = match input.rfind('/') {
        Some(index) => (&input[..=index], &input[index + 1..]),
        None => ("", input),
    };
    // A `.` prefix completes hidden directories; `..` never names a child.
    if prefix.starts_with("..") || prefix.starts_with('~') {
        return Plan::Candidates(Vec::new());
    }
    let guest_directory = if directory.is_empty() {
        Ok(guest_home.to_path_buf())
    } else {
        resolve(guest_home, directory)
    };
    match guest_directory {
        Ok(guest_directory) => Plan::List(Query {
            directory: guest_directory,
            typed_directory: directory.into(),
            prefix: prefix.into(),
        }),
        Err(_) => Plan::Candidates(Vec::new()),
    }
}

/// The names the guest listed that may be offered, sorted and without
/// duplicates.
pub(super) fn offerable(names: Vec<String>) -> Vec<String> {
    names
        .into_iter()
        // The guest is untrusted: a name must be one plain path component,
        // control characters could drive the terminal, and format
        // characters could make it look like another name. U+FFFD marks
        // bytes that were not UTF-8: no directory has the decoded name.
        .filter(|name| {
            !matches!(name.as_str(), "" | "." | "..")
                && !name.contains('/')
                && !name.contains(char::REPLACEMENT_CHARACTER)
                && !name.chars().any(is_unsafe_to_show)
        })
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

impl Query {
    /// The offerable names that complete the input, as indices into `names`.
    /// The typed directory is not copied into each one; `candidate` makes the
    /// replacement value of the one that is shown.
    pub(super) fn matches(&self, names: &[String]) -> Vec<usize> {
        let prefix = self.prefix.as_str();
        names
            .iter()
            .enumerate()
            // Follow the shell convention: hidden directories need a leading dot.
            .filter(|(_, name)| {
                name.starts_with(prefix) && (prefix.starts_with('.') || !name.starts_with('.'))
            })
            .map(|(index, _)| index)
            .collect()
    }

    /// The whole replacement value for a listed name.
    pub(super) fn candidate(&self, name: &str) -> String {
        format!("{}{name}/", self.typed_directory)
    }
}

/// A guest listing that Tab is waiting for: the `question`-th of the session.
/// An answer to any other question is stale: it was replaced or abandoned.
struct PendingListing {
    question: u64,
    query: Query,
    started: Instant,
}

/// What the instance needs before Tab can complete inside the guest. The
/// prompt offers the fix until it works or the prompt closes.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Blocked {
    Stopped,
    /// Why only a restart helps.
    NeedsRestart(String),
}

/// The candidates of one guest directory. Typing narrows them from the names
/// already listed, without asking the guest again; Tab and the arrows show
/// one in the input without closing the menu.
pub(super) struct Menu {
    /// The input as a query of the listed directory: the typed directory
    /// every candidate starts with is held here once.
    query: Query,
    /// The offerable names the guest listed.
    names: Vec<String>,
    /// The names that complete the input, as indices into `names`.
    pub(super) matches: Vec<usize>,
    pub(super) selected: Option<usize>,
    /// The first row shown.
    offset: usize,
    /// The input as typed, which Esc restores after browsing.
    typed: String,
}

impl Menu {
    /// The whole replacement value of the `index`-th match.
    pub(super) fn candidate(&self, index: usize) -> String {
        self.query.candidate(&self.names[self.matches[index]])
    }

    fn select(&mut self, index: usize) {
        self.selected = Some(index);
        if index < self.offset {
            self.offset = index;
        } else if index >= self.offset + MENU_ROWS {
            self.offset = index + 1 - MENU_ROWS;
        }
    }
}

/// Completion for one prompt. Every method that may change the input takes
/// it and returns whether it did, so the prompt can update what depends on
/// it. Whatever happens to a completion, the input stays editable.
pub(super) struct Completer {
    guest_home: PathBuf,
    /// Whether the sandbox has completion turned on, so the key line offers
    /// it. Tab still asks without it, and says that it is turned off.
    pub(super) enabled: bool,
    pub(super) menu: Option<Menu>,
    /// Completion ended the input with this slash: typing `/` steps over it,
    /// so `/e` Tab `/` gives `/etc/`, not `/etc//`.
    added_slash: bool,
    /// Started on the first Tab that needs the guest, ended with the prompt:
    /// dropping it ends the guest's session.
    session: Option<Box<dyn Session>>,
    connect: Connect,
    /// A connection under way, and what to ask once it is made: `None`
    /// after the input changed, until the next Tab.
    connecting: Option<(Connecting, Option<Query>)>,
    pending: Option<PendingListing>,
    /// How long a question waits for its answer.
    pub(super) timeout: Duration,
    blocked: Option<Blocked>,
    control: Control,
    /// A start or restart running in the background; Tab runs once it is up.
    bringing_up: Option<(Lifecycle, mpsc::Receiver<BroughtUp>)>,
    /// Ctrl+R was pressed once; pressing it again restarts.
    confirm_restart: bool,
    /// What the last start said, such as recovery mode; kept until closing.
    pub(super) warning: Option<String>,
    /// Why Tab found nothing, or that it is still asking the guest.
    pub(super) notice: Option<String>,
}

impl Completer {
    pub(super) fn new(guest_home: PathBuf, connect: Connect, control: Control) -> Self {
        Self {
            guest_home,
            enabled: true,
            menu: None,
            added_slash: false,
            session: None,
            connect,
            connecting: None,
            pending: None,
            timeout: ANSWER_TIMEOUT,
            blocked: None,
            control,
            bringing_up: None,
            confirm_restart: false,
            warning: None,
            notice: None,
        }
    }

    /// Waiting for the guest or for the instance to come up on behalf of a
    /// Tab; the next Tab waits too.
    pub(super) fn busy(&self) -> bool {
        self.pending.is_some()
            || self.bringing_up.is_some()
            || matches!(self.connecting, Some((_, Some(_))))
    }

    /// Anything under way in the background, whose outcome the prompt shows
    /// as soon as it comes: the selector then checks more often.
    pub(super) fn waiting(&self) -> bool {
        self.busy() || self.connecting.is_some()
    }

    /// A menu candidate is shown in the input; Enter accepts it.
    pub(super) fn browsing(&self) -> bool {
        self.menu
            .as_ref()
            .is_some_and(|menu| menu.selected.is_some())
    }

    /// Ctrl+R was pressed once; returns whether it had been, and forgets it.
    pub(super) fn take_confirmation(&mut self) -> bool {
        std::mem::take(&mut self.confirm_restart)
    }

    /// The input changed by hand: abandon any listing and narrow the menu.
    /// The session, or the connection under way, stays for the next Tab.
    pub(super) fn edited(&mut self, input: &str) {
        self.added_slash = false;
        self.pending = None;
        self.notice = None;
        if let Some((_, query)) = &mut self.connecting {
            *query = None;
        }
        let narrowed = match (&mut self.menu, plan(&self.guest_home, input)) {
            (Some(menu), Plan::List(query)) if query.directory == menu.query.directory => {
                menu.matches = query.matches(&menu.names);
                menu.query = query;
                menu.selected = None;
                menu.offset = 0;
                menu.typed = input.to_owned();
                true
            }
            _ => false,
        };
        // Another directory: its names were never listed.
        if !narrowed {
            self.menu = None;
        }
    }

    /// Typing `/` right after a completed directory steps over its slash.
    /// Returns whether it did; otherwise the prompt types the character.
    pub(super) fn steps_over(&mut self, character: char, input: &str) -> bool {
        if character == '/' && self.added_slash && input.ends_with('/') {
            self.accept();
            self.added_slash = false;
            return true;
        }
        false
    }

    /// Tab with no menu and no host-path rewrite: ask the guest for the
    /// directories that complete the input.
    pub(super) fn complete(&mut self, input: &mut String) -> bool {
        if self.busy() {
            return false;
        }
        if self.menu.is_some() {
            return self.step(input, 1);
        }
        match plan(&self.guest_home, input) {
            Plan::Candidates(candidates) => match candidates.into_iter().next() {
                Some(candidate) => {
                    self.insert(input, candidate);
                    return true;
                }
                None => self.notice = Some("No matching directories.".into()),
            },
            Plan::List(query) => self.ask(query),
        }
        false
    }

    /// Show the next (or previous) candidate in the input; the menu stays.
    pub(super) fn step(&mut self, input: &mut String, step: isize) -> bool {
        let Some(menu) = &mut self.menu else {
            return false;
        };
        let count = menu.matches.len();
        if count == 0 {
            return false;
        }
        let index = match (menu.selected, step > 0) {
            (None, true) => 0,
            (None, false) => count - 1,
            (Some(index), true) => (index + 1) % count,
            (Some(index), false) => (index + count - 1) % count,
        };
        menu.select(index);
        *input = menu.candidate(index);
        self.added_slash = true;
        self.notice = None;
        true
    }

    /// Keep what the input shows and close the menu.
    pub(super) fn accept(&mut self) {
        self.menu = None;
    }

    /// Esc in the menu: close it and restore what was typed before browsing.
    pub(super) fn close_menu(&mut self, input: &mut String) -> bool {
        let Some(menu) = self.menu.take() else {
            return false;
        };
        *input = menu.typed;
        self.edited(input);
        true
    }

    fn insert(&mut self, input: &mut String, candidate: String) {
        *input = candidate;
        self.edited(input);
        self.added_slash = input.ends_with('/');
    }

    /// Ask the guest about `query`'s directory, connecting first if needed.
    /// Nothing here waits: a connection is made in the background, and
    /// `poll` asks once it is.
    fn ask(&mut self, query: Query) {
        let Some(session) = &mut self.session else {
            // A connection under way after an edit: it asks this instead.
            let mut connecting = match self.connecting.take() {
                Some((connecting, _)) => connecting,
                None => (self.connect)(),
            };
            match connecting() {
                Some(connected) => self.connected(connected, Some(query)),
                None => {
                    self.connecting = Some((connecting, Some(query)));
                    self.notice = Some("Connecting to the instance…".into());
                }
            }
            return;
        };
        let question = match session.ask(&query.directory) {
            Ok(question) => question,
            Err(reason) => {
                self.session = None;
                self.notice = Some(reason);
                return;
            }
        };
        self.pending = Some(PendingListing {
            question,
            query,
            started: Instant::now(),
        });
        self.notice = Some("Asking the guest…".into());
    }

    /// A connection's outcome: ask `query` in the new session, or say what
    /// stands in the way. Without a query (the input changed meanwhile), a
    /// failure is only shown by the next Tab.
    fn connected(&mut self, connected: Connected, query: Option<Query>) {
        self.notice = None;
        match connected {
            Ok(session) => {
                self.blocked = None;
                self.session = Some(session);
                if let Some(query) = query {
                    self.ask(query);
                }
            }
            // The second Tab on a stopped instance starts it.
            Err(Unavailable::Stopped)
                if query.is_some() && self.blocked == Some(Blocked::Stopped) =>
            {
                self.bring_up(Lifecycle::Start);
            }
            Err(Unavailable::Stopped) => self.blocked = Some(Blocked::Stopped),
            Err(Unavailable::NeedsRestart(reason)) => {
                self.blocked = Some(Blocked::NeedsRestart(reason));
            }
            Err(Unavailable::Failed(reason)) => {
                self.blocked = None;
                if query.is_some() {
                    self.notice = Some(reason);
                }
            }
        }
    }

    /// Ctrl+R: restart an instance that cannot complete otherwise, but only
    /// when pressed twice, since a restart closes every session inside it.
    pub(super) fn restart(&mut self, confirming: bool) {
        if self.bringing_up.is_some() || !matches!(self.blocked, Some(Blocked::NeedsRestart(_))) {
            return;
        }
        if confirming {
            self.bring_up(Lifecycle::Restart);
        } else {
            self.confirm_restart = true;
        }
    }

    fn bring_up(&mut self, lifecycle: Lifecycle) {
        // A restart ends the session anyway.
        self.session = None;
        self.connecting = None;
        self.pending = None;
        self.notice = None;
        self.bringing_up = Some((lifecycle, (self.control)(lifecycle)));
    }

    /// Take the guest's answer once it arrives, notice a session that ended,
    /// or give up after the timeout; complete once the instance is up.
    pub(super) fn poll(&mut self, input: &mut String) -> bool {
        let mut changed = false;
        if let Some((connecting, _)) = &mut self.connecting
            && let Some(connected) = connecting()
            && let Some((_, query)) = self.connecting.take()
        {
            self.connected(connected, query);
        }
        if let Some((lifecycle, receiver)) = &self.bringing_up {
            let lifecycle = *lifecycle;
            let outcome = match receiver.try_recv() {
                Err(mpsc::TryRecvError::Empty) => None,
                Ok(outcome) => Some(outcome),
                Err(mpsc::TryRecvError::Disconnected) => {
                    Some(Err("it stopped without saying why".into()))
                }
            };
            if let Some(outcome) = outcome {
                self.bringing_up = None;
                match outcome {
                    Ok(warning) => {
                        self.blocked = None;
                        if warning.is_some() {
                            self.warning = warning;
                        }
                        // Do what the Tab that asked for this would have done.
                        changed |= self.complete(input);
                    }
                    Err(reason) => {
                        let verb = match lifecycle {
                            Lifecycle::Start => "start",
                            Lifecycle::Restart => "restart",
                        };
                        self.notice = Some(format!("Could not {verb} the instance: {reason}"));
                    }
                }
            }
        }
        while let Some(event) = self
            .session
            .as_mut()
            .and_then(|session| session.next_event())
        {
            match event {
                GuestEvent::Answer { question, listing } => {
                    if self
                        .pending
                        .as_ref()
                        .is_none_or(|pending| pending.question != question)
                    {
                        continue;
                    }
                    let query = self.pending.take().map(|pending| pending.query);
                    self.notice = None;
                    match (listing, query) {
                        (Ok(names), Some(query)) => changed |= self.listed(input, query, names),
                        // The guest says only why; the directory is in the
                        // input already.
                        (Err(reason), _) => {
                            self.notice = Some(format!("Completion failed: {reason}"));
                        }
                        (Ok(_), None) => (),
                    }
                }
                GuestEvent::Ended(reason) => {
                    self.session = None;
                    if self.pending.take().is_some() {
                        self.notice = Some(reason);
                    }
                }
            }
        }
        if self
            .pending
            .as_ref()
            .is_some_and(|pending| pending.started.elapsed() >= self.timeout)
        {
            // The next Tab connects afresh instead of waiting on this session.
            self.pending = None;
            self.session = None;
            self.notice = Some(format!(
                "The guest did not answer within {:?}.",
                self.timeout
            ));
        }
        changed
    }

    /// One match is taken outright; several fill in what they share and
    /// open the menu with nothing chosen yet.
    fn listed(&mut self, input: &mut String, query: Query, names: Vec<String>) -> bool {
        let names = offerable(names);
        let matches = query.matches(&names);
        match matches[..] {
            [] => {
                self.notice = Some("No matching directories.".into());
                false
            }
            [only] => {
                self.insert(input, query.candidate(&names[only]));
                true
            }
            _ => {
                let matched: Vec<&str> =
                    matches.iter().map(|&index| names[index].as_str()).collect();
                let common = query.typed_directory.clone() + common_prefix(&matched);
                let changed = common.len() > input.len();
                if changed {
                    *input = common;
                    self.edited(input);
                }
                self.menu = Some(Menu {
                    query,
                    names,
                    matches,
                    selected: None,
                    offset: 0,
                    typed: input.clone(),
                });
                changed
            }
        }
    }

    /// The menu's rows, shown in place of the host-path hint.
    pub(super) fn menu_lines(&self) -> Option<Vec<Line<'_>>> {
        let menu = self.menu.as_ref()?;
        let dim = Style::new().add_modifier(Modifier::DIM);
        if menu.matches.is_empty() {
            return Some(vec![Line::styled("  (no matches)", dim)]);
        }
        let mut lines: Vec<Line<'_>> = menu
            .matches
            .iter()
            .enumerate()
            .skip(menu.offset)
            .take(MENU_ROWS)
            .map(|(index, &listed)| {
                // Like a shell, list the last component; the input shows the rest.
                let name = format!("{}/", menu.names[listed]);
                if menu.selected == Some(index) {
                    Line::styled(
                        format!("▸ {name}"),
                        Style::new().add_modifier(Modifier::REVERSED),
                    )
                } else {
                    Line::raw(format!("  {name}"))
                }
            })
            .collect();
        if menu.matches.len() > MENU_ROWS {
            let position = menu
                .selected
                .map_or_else(|| "-".into(), |index| (index + 1).to_string());
            lines.push(Line::styled(
                format!("  {position}/{}", menu.matches.len()),
                dim,
            ));
        }
        Some(lines)
    }

    /// What needs attention, most urgent first; one line at most.
    pub(super) fn status(&self, instance: &str) -> Option<Line<'_>> {
        let warning = Style::new().fg(Color::Yellow);
        if self.confirm_restart {
            return Some(Line::styled(
                format!("Press Ctrl+R again to restart {instance}; this closes its open sessions."),
                warning,
            ));
        }
        if let Some((lifecycle, _)) = &self.bringing_up {
            return Some(Line::styled(
                match lifecycle {
                    Lifecycle::Start => "Starting the instance…",
                    Lifecycle::Restart => "Restarting the instance…",
                },
                warning,
            ));
        }
        if let Some(notice) = &self.notice {
            return Some(Line::styled(notice.as_str(), warning));
        }
        match &self.blocked {
            Some(Blocked::Stopped) => Some(Line::styled(
                "The instance is stopped. Tab again: start it and complete.",
                warning,
            )),
            Some(Blocked::NeedsRestart(reason)) => Some(Line::styled(
                format!("{reason} Ctrl+R: restart it (closes its open sessions)."),
                warning,
            )),
            None => self
                .warning
                .as_deref()
                .map(|text| Line::styled(text, warning)),
        }
    }

    pub(super) fn keys(&self) -> &'static str {
        match &self.menu {
            Some(menu) if menu.selected.is_some() => {
                "Tab/↓ Shift+Tab/↑: choose   Enter: accept   Esc: back"
            }
            Some(_) => "Tab/↓ Shift+Tab/↑: choose   type to filter   Enter: save   Esc: close list",
            None if self.enabled => "Tab: complete   Enter: save   Esc: cancel   Ctrl+U: clear",
            None => "Enter: save   Esc: cancel   Ctrl+U: clear",
        }
    }
}

/// The longest prefix all names share, on a character boundary.
fn common_prefix<'a>(names: &[&'a str]) -> &'a str {
    let Some((&first, rest)) = names.split_first() else {
        return "";
    };
    let mut end = first.len();
    for candidate in rest {
        end = first
            .char_indices()
            .zip(candidate.chars())
            .find(|((_, a), b)| a != b)
            .map_or(end.min(candidate.len()), |((index, _), _)| index.min(end));
    }
    &first[..end]
}

#[cfg(test)]
mod tests;
