//! The entry-directory prompt with completion, against a fake guest.

use super::super::directory_prompt::{DirectoryPrompt, Outcome};
use super::*;
use crate::{Choice, InstanceState, Profile};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::{
    cell::RefCell,
    collections::{BTreeMap, VecDeque},
    fs,
    rc::Rc,
    thread,
};

type Listing = std::result::Result<Vec<String>, String>;
type Answer = Box<dyn Fn(&Path) -> Listing>;

/// What a fake guest does and what happened to it, shared with the test.
#[derive(Default)]
struct Guest {
    answer: Option<Answer>,
    refuse: Option<Unavailable>,
    fail_request: Option<String>,
    connects: usize,
    open: usize,
    requests: Vec<(u64, PathBuf)>,
    events: VecDeque<GuestEvent>,
    /// Each start or restart asked for, with the sender that ends it.
    lifecycles: Vec<(Lifecycle, mpsc::Sender<BroughtUp>)>,
}

type Shared = Rc<RefCell<Guest>>;

/// Numbers its questions from 1, like a guest session.
struct FakeSession(Shared, u64);

impl Session for FakeSession {
    fn ask(&mut self, directory: &Path) -> std::result::Result<u64, String> {
        let mut guest = self.0.borrow_mut();
        if let Some(reason) = guest.fail_request.clone() {
            return Err(reason);
        }
        self.1 += 1;
        let question = self.1;
        guest.requests.push((question, directory.to_path_buf()));
        if let Some(answer) = &guest.answer {
            let listing = answer(directory);
            guest
                .events
                .push_back(GuestEvent::Answer { question, listing });
        }
        Ok(question)
    }

    fn next_event(&mut self) -> Option<GuestEvent> {
        self.0.borrow_mut().events.pop_front()
    }
}

impl Drop for FakeSession {
    fn drop(&mut self) {
        self.0.borrow_mut().open -= 1;
    }
}

fn guest() -> Shared {
    Shared::default()
}

/// Connects at once, as soon as the prompt asks.
fn connect(guest: &Shared) -> Connect {
    let guest = Rc::clone(guest);
    Box::new(move || {
        let mut connected = Some(connect_now(&guest));
        Box::new(move || connected.take())
    })
}

fn connect_now(guest: &Shared) -> Connected {
    let mut state = guest.borrow_mut();
    state.connects += 1;
    if let Some(reason) = state.refuse.clone() {
        return Err(reason);
    }
    state.open += 1;
    Ok(Box::new(FakeSession(Rc::clone(guest), 0)) as Box<dyn Session>)
}

/// Connects only once `ready` is set, like a guest that is slow to accept;
/// until then the prompt must not wait.
fn connect_when(guest: &Shared, ready: &Rc<RefCell<bool>>) -> Connect {
    let (guest, ready) = (Rc::clone(guest), Rc::clone(ready));
    Box::new(move || {
        let (guest, ready) = (Rc::clone(&guest), Rc::clone(&ready));
        let mut done = false;
        Box::new(move || {
            if done || !*ready.borrow() {
                return None;
            }
            done = true;
            Some(connect_now(&guest))
        })
    })
}

fn control(guest: &Shared) -> Control {
    let guest = Rc::clone(guest);
    Box::new(move |lifecycle| {
        let (sender, receiver) = mpsc::channel();
        guest.borrow_mut().lifecycles.push((lifecycle, sender));
        receiver
    })
}

fn no_control() -> Control {
    Box::new(|_| panic!("this test starts nothing"))
}

fn prompt_with(host_home: Option<&Path>, input: &str, connect: Connect) -> DirectoryPrompt {
    DirectoryPrompt::new(
        Choice {
            profile: 0,
            instance: "n-test".into(),
            state: InstanceState::default(),
        },
        input.into(),
        PathBuf::from("/home/test"),
        host_home.map(Path::to_path_buf),
        connect,
        no_control(),
    )
}

/// A prompt on `input` whose guest lists directories with `answer`.
fn listing_prompt(
    input: &str,
    answer: impl Fn(&Path) -> Listing + 'static,
) -> (Shared, DirectoryPrompt) {
    let guest = guest();
    guest.borrow_mut().answer = Some(Box::new(answer));
    let mut prompt = prompt_with(None, input, connect(&guest));
    prompt.completion.control = control(&guest);
    (guest, prompt)
}

fn prompt(host_home: Option<&Path>, input: &str) -> DirectoryPrompt {
    prompt_with(
        host_home,
        input,
        Box::new(|| panic!("this test needs no guest")),
    )
}

fn text(prompt: &DirectoryPrompt) -> String {
    prompt
        .lines()
        .iter()
        .map(|line| line.to_string())
        .collect::<Vec<_>>()
        .join("\n")
}

fn type_text(prompt: &mut DirectoryPrompt, text: &str) {
    text.chars()
        .for_each(|character| prompt.type_character(character));
}

fn press(prompt: &mut DirectoryPrompt, code: KeyCode) -> Outcome {
    prompt.key(KeyEvent::new(code, KeyModifiers::NONE))
}

fn ctrl(prompt: &mut DirectoryPrompt, character: char) -> Outcome {
    prompt.key(KeyEvent::new(
        KeyCode::Char(character),
        KeyModifiers::CONTROL,
    ))
}

fn candidates(prompt: &DirectoryPrompt) -> Vec<String> {
    prompt
        .completion
        .menu
        .as_ref()
        .map_or_else(Vec::new, |menu| {
            (0..menu.matches.len())
                .map(|index| menu.candidate(index))
                .collect()
        })
}

fn names(names: &[&str]) -> Listing {
    Ok(names.iter().map(|name| name.to_string()).collect())
}

fn profile(state: &Path) -> Profile {
    Profile {
        dir: PathBuf::new(),
        values: BTreeMap::from([
            ("state".into(), state.to_string_lossy().into_owned()),
            ("home".into(), "/home/test".into()),
            ("name".into(), "dev".into()),
            ("supervisorContract".into(), "2".into()),
            ("persistent".into(), "1".into()),
            // A sandbox with completion turned on.
            ("directoryCompletion".into(), "1".into()),
        ]),
        mounts: Vec::new(),
        host_environment: Vec::new(),
        session_rules: Vec::new(),
        system_rules: Vec::new(),
        pasta: Vec::new(),
    }
}

fn answer(question: u64, listed: &[&str]) -> GuestEvent {
    GuestEvent::Answer {
        question,
        listing: names(listed),
    }
}

#[test]
fn several_matches_fill_in_their_common_part_and_open_a_menu() {
    let (guest, mut prompt) = listing_prompt("/etc/ni", |path: &Path| match path.to_str() {
        Some("/etc") => names(&["nix", "nixos", "passwd"]),
        Some("/etc/nixos") => names(&["modules"]),
        _ => names(&[]),
    });
    // Opening the prompt and typing start nothing.
    assert_eq!(guest.borrow().connects, 0);
    press(&mut prompt, KeyCode::Tab);
    assert!(text(&prompt).contains("Asking the guest"));
    prompt.poll();
    // Nothing is chosen yet: the input only gains what both share.
    assert_eq!(prompt.input, "/etc/nix");
    assert_eq!(candidates(&prompt), ["/etc/nix/", "/etc/nixos/"]);
    let shown = text(&prompt);
    assert!(shown.contains("  nix/\n  nixos/"), "{shown}");
    assert!(shown.contains("type to filter"), "{shown}");
    // Tab and the arrows show a candidate in the input; the menu stays.
    press(&mut prompt, KeyCode::Tab);
    assert_eq!(prompt.input, "/etc/nix/");
    assert!(text(&prompt).contains("▸ nix/"));
    press(&mut prompt, KeyCode::Down);
    assert_eq!(prompt.input, "/etc/nixos/");
    press(&mut prompt, KeyCode::Tab);
    assert_eq!(prompt.input, "/etc/nix/");
    press(&mut prompt, KeyCode::Up);
    assert_eq!(prompt.input, "/etc/nixos/");
    assert!(prompt.completion.menu.is_some());
    // `/` takes the shown candidate without doubling its slash.
    press(&mut prompt, KeyCode::Char('/'));
    assert_eq!(prompt.input, "/etc/nixos/");
    assert!(prompt.completion.menu.is_none());
    // A single match is taken outright.
    press(&mut prompt, KeyCode::Tab);
    prompt.poll();
    assert_eq!(prompt.input, "/etc/nixos/modules/");
    assert!(prompt.completion.menu.is_none());
    press(&mut prompt, KeyCode::Tab);
    prompt.poll();
    assert_eq!(prompt.input, "/etc/nixos/modules/");
    assert!(text(&prompt).contains("No matching directories."));
    // Browsing asked nothing; every listing went through one session.
    let guest = guest.borrow();
    assert_eq!(guest.connects, 1);
    assert_eq!(
        guest.requests,
        [
            (1, "/etc".into()),
            (2, "/etc/nixos".into()),
            (3, "/etc/nixos/modules".into())
        ]
    );
}

#[test]
fn the_prompt_stays_usable_while_it_connects_and_asks_once_connected() {
    let guest = guest();
    guest.borrow_mut().answer = Some(Box::new(|path: &Path| match path.to_str() {
        Some("/etc") => names(&["nixos"]),
        Some("/") => names(&["etc", "home"]),
        _ => names(&[]),
    }));
    let ready = Rc::new(RefCell::new(false));
    let mut prompt = prompt_with(None, "/etc/n", connect_when(&guest, &ready));
    press(&mut prompt, KeyCode::Tab);
    assert!(text(&prompt).contains("Connecting to the instance…"));
    assert!(prompt.completion.busy());
    // A second Tab waits for the same connection.
    press(&mut prompt, KeyCode::Tab);
    prompt.poll();
    assert_eq!(guest.borrow().connects, 0);
    // Typing works meanwhile, and forgets what Tab asked for.
    clear(&mut prompt);
    type_text(&mut prompt, "/h");
    assert_eq!(prompt.input, "/h");
    assert!(!text(&prompt).contains("Connecting"));
    assert!(!prompt.completion.busy());
    assert!(prompt.completion.waiting());
    // The next Tab asks about the new input over the same connection.
    press(&mut prompt, KeyCode::Tab);
    assert!(text(&prompt).contains("Connecting to the instance…"));
    *ready.borrow_mut() = true;
    prompt.poll();
    assert_eq!(prompt.input, "/home/");
    let guest = guest.borrow();
    assert_eq!(guest.connects, 1);
    assert_eq!(guest.requests, [(1, "/".into())]);
}

#[test]
fn a_connection_that_fails_after_an_edit_says_so_on_the_next_tab() {
    let guest = guest();
    guest.borrow_mut().refuse = Some(Unavailable::Failed(
        "Completion failed: the instance did not accept the connection within 30s".into(),
    ));
    let ready = Rc::new(RefCell::new(false));
    let mut prompt = prompt_with(None, "/e", connect_when(&guest, &ready));
    press(&mut prompt, KeyCode::Tab);
    type_text(&mut prompt, "t");
    *ready.borrow_mut() = true;
    prompt.poll();
    // Nobody asked any more: the failure is not shown over the typing.
    assert!(!text(&prompt).contains("did not accept"));
    assert!(!prompt.completion.waiting());
    // The next Tab connects again and shows why it failed.
    press(&mut prompt, KeyCode::Tab);
    prompt.poll();
    assert!(text(&prompt).contains("did not accept the connection within 30s"));
    assert_eq!(guest.borrow().connects, 2);
    assert_eq!(prompt.input, "/et");
}

#[test]
fn a_slash_after_a_completed_directory_steps_over_it_and_tab_lists_inside() {
    let (guest, mut prompt) = listing_prompt("/e", |path: &Path| match path.to_str() {
        Some("/") => names(&["etc", "home"]),
        Some("/etc") => names(&["X11", "nixos"]),
        _ => names(&[]),
    });
    press(&mut prompt, KeyCode::Tab);
    prompt.poll();
    assert_eq!(prompt.input, "/etc/");
    press(&mut prompt, KeyCode::Char('/'));
    assert_eq!(prompt.input, "/etc/");
    // The next Tab lists the directory without changing the input.
    press(&mut prompt, KeyCode::Tab);
    prompt.poll();
    assert_eq!(prompt.input, "/etc/");
    assert_eq!(candidates(&prompt), ["/etc/X11/", "/etc/nixos/"]);
    // Only a slash completion added is stepped over.
    press(&mut prompt, KeyCode::Esc);
    type_text(&mut prompt, "/");
    assert_eq!(prompt.input, "/etc//");
    assert_eq!(guest.borrow().requests.len(), 2);
}

#[test]
fn typing_narrows_the_menu_from_the_listing_without_asking_again() {
    let (guest, mut prompt) =
        listing_prompt("/", |_: &Path| names(&["bin", "boot", "etc", ".hidden"]));
    press(&mut prompt, KeyCode::Tab);
    prompt.poll();
    assert_eq!(candidates(&prompt), ["/bin/", "/boot/", "/etc/"]);
    type_text(&mut prompt, "b");
    assert_eq!(candidates(&prompt), ["/bin/", "/boot/"]);
    type_text(&mut prompt, "o");
    assert_eq!(candidates(&prompt), ["/boot/"]);
    press(&mut prompt, KeyCode::Backspace);
    press(&mut prompt, KeyCode::Backspace);
    assert_eq!(candidates(&prompt), ["/bin/", "/boot/", "/etc/"]);
    // Hidden directories appear once a dot is typed, as in a shell.
    type_text(&mut prompt, ".");
    assert_eq!(candidates(&prompt), ["/.hidden/"]);
    press(&mut prompt, KeyCode::Backspace);
    type_text(&mut prompt, "x");
    assert!(candidates(&prompt).is_empty());
    assert!(text(&prompt).contains("(no matches)"));
    // Typing into another directory closes the menu: it was never listed.
    type_text(&mut prompt, "/");
    assert!(prompt.completion.menu.is_none());
    assert_eq!(prompt.input, "/x/");
    assert_eq!(guest.borrow().requests.len(), 1);
}

/// The text a menu holds for its candidates.
fn held(menu: &Menu) -> usize {
    menu.names.iter().map(String::len).sum::<usize>()
        + menu.matches.len() * size_of::<usize>()
        + menu.query.typed_directory.len()
        + menu.query.prefix.len()
        + menu.typed.len()
}

#[test]
fn the_menu_holds_the_typed_directory_once_not_per_candidate() {
    // A long directory and a large listing, both within the wire limits.
    let directory = "/d".repeat(1000) + "/";
    let listed: Vec<String> = (0..2000).map(|index| format!("n{index:04}")).collect();
    let listed_bytes: usize = listed.iter().map(String::len).sum();
    let answer = listed.clone();
    let (_, mut prompt) = listing_prompt(&directory, move |_: &Path| Ok(answer.clone()));
    press(&mut prompt, KeyCode::Tab);
    prompt.poll();
    // Every name starts with `n`, which the input gains.
    assert_eq!(prompt.input, format!("{directory}n"));
    assert_eq!(candidates(&prompt).len(), 2000);
    assert_eq!(candidates(&prompt)[0], format!("{directory}n0000/"));
    // Listing, typing to narrow and browsing never copy the directory per
    // candidate.
    let bound = 4 * (directory.len() + listed_bytes);
    let menu = prompt.completion.menu.as_ref().unwrap();
    assert!(held(menu) < bound, "{} bytes after listing", held(menu));
    for step in ["1", "9"] {
        type_text(&mut prompt, step);
        let menu = prompt.completion.menu.as_ref().unwrap();
        assert!(held(menu) < bound, "{} bytes after {step}", held(menu));
    }
    assert_eq!(candidates(&prompt).len(), 100);
    press(&mut prompt, KeyCode::Tab);
    assert_eq!(prompt.input, format!("{directory}n1900/"));
    let menu = prompt.completion.menu.as_ref().unwrap();
    assert!(held(menu) < bound, "{} bytes after Tab", held(menu));
}

#[test]
fn typing_after_a_shown_candidate_continues_from_it() {
    let (_, mut prompt) = listing_prompt("/", |_: &Path| names(&["etc", "home"]));
    press(&mut prompt, KeyCode::Tab);
    prompt.poll();
    press(&mut prompt, KeyCode::Tab);
    assert_eq!(prompt.input, "/etc/");
    type_text(&mut prompt, "n");
    assert_eq!(prompt.input, "/etc/n");
    assert!(prompt.completion.menu.is_none());
}

#[test]
fn esc_and_enter_close_the_menu_before_they_close_the_prompt() {
    let (_, mut prompt) = listing_prompt("/", |_: &Path| names(&["etc", "home"]));
    press(&mut prompt, KeyCode::Tab);
    prompt.poll();
    press(&mut prompt, KeyCode::Tab);
    assert!(text(&prompt).contains("Enter: accept"));
    // Esc undoes browsing and closes the menu.
    assert_eq!(press(&mut prompt, KeyCode::Esc), Outcome::Stay);
    assert_eq!(prompt.input, "/");
    assert!(prompt.completion.menu.is_none());
    assert_eq!(press(&mut prompt, KeyCode::Esc), Outcome::Cancel);
    // Enter takes a shown candidate; with none shown, it saves.
    press(&mut prompt, KeyCode::Tab);
    prompt.poll();
    press(&mut prompt, KeyCode::Up);
    assert_eq!(press(&mut prompt, KeyCode::Enter), Outcome::Stay);
    assert_eq!(prompt.input, "/home/");
    assert!(prompt.completion.menu.is_none());
    assert_eq!(press(&mut prompt, KeyCode::Enter), Outcome::Save);
    clear(&mut prompt);
    type_text(&mut prompt, "/");
    press(&mut prompt, KeyCode::Tab);
    prompt.poll();
    assert!(prompt.completion.menu.is_some());
    assert_eq!(press(&mut prompt, KeyCode::Enter), Outcome::Save);
}

#[test]
fn a_long_menu_scrolls_to_keep_the_selection_in_view() {
    let (_, mut prompt) = listing_prompt("/", |_: &Path| {
        names(&["a", "b", "c", "d", "e", "f", "g", "h", "i"])
    });
    press(&mut prompt, KeyCode::Tab);
    prompt.poll();
    let shown = text(&prompt);
    assert!(shown.contains("  f/") && !shown.contains("  g/"), "{shown}");
    assert!(shown.contains("-/9"), "{shown}");
    press(&mut prompt, KeyCode::Up);
    let shown = text(&prompt);
    assert!(shown.contains("▸ i/") && !shown.contains("  c/"), "{shown}");
    assert!(shown.contains("9/9"), "{shown}");
    press(&mut prompt, KeyCode::Tab);
    assert!(text(&prompt).contains("▸ a/"));
}

#[test]
fn stale_answers_are_ignored_and_the_session_stays_open_while_editing() {
    let guest = guest();
    let mut prompt = prompt_with(None, "/etc/", connect(&guest));
    prompt.tab();
    assert!(prompt.completion.pending.is_some());
    // Tab while waiting does not ask again.
    prompt.tab();
    assert_eq!(guest.borrow().requests.len(), 1);
    type_text(&mut prompt, "x");
    assert!(prompt.completion.pending.is_none());
    assert!(!text(&prompt).contains("Asking the guest"));
    // The guest's late answer to the abandoned request changes nothing.
    guest.borrow_mut().events.push_back(answer(1, &["nixos"]));
    prompt.poll();
    assert_eq!(prompt.input, "/etc/x");
    assert!(prompt.completion.menu.is_none());
    // The next Tab reuses the session; only its own answer applies.
    type_text(&mut prompt, "/");
    prompt.tab();
    guest
        .borrow_mut()
        .events
        .extend([answer(1, &["stale"]), answer(2, &["sub"])]);
    prompt.poll();
    assert_eq!(prompt.input, "/etc/x/sub/");
    assert_eq!(guest.borrow().connects, 1);
    assert_eq!(guest.borrow().open, 1);
    // Closing the prompt ends the session, closing the guest's stdin.
    drop(prompt);
    assert_eq!(guest.borrow().open, 0);
}

#[test]
fn ended_sessions_are_replaced_on_the_next_tab() {
    let (guest, mut prompt) = listing_prompt("/", |_: &Path| names(&["a"]));
    prompt.tab();
    prompt.poll();
    assert_eq!(guest.borrow().connects, 1);
    // A session that ends while idle is dropped quietly and replaced.
    guest
        .borrow_mut()
        .events
        .push_back(GuestEvent::Ended("Completion failed: gone".into()));
    clear(&mut prompt);
    type_text(&mut prompt, "/");
    prompt.poll();
    assert!(!text(&prompt).contains("gone"));
    assert_eq!(guest.borrow().open, 0);
    prompt.tab();
    prompt.poll();
    assert_eq!(guest.borrow().connects, 2);
    assert_eq!(prompt.input, "/a/");
}

#[test]
fn a_listing_error_shows_only_the_reason() {
    // The guest says only why; the directory is already in the input above,
    // so the notice spends no width repeating it.
    for input in ["/ro", "~/", "/etc/ni"] {
        let (_guest, mut prompt) = listing_prompt(input, |_: &Path| {
            Err("Permission denied (os error 13)".into())
        });
        prompt.tab();
        prompt.poll();
        assert_eq!(
            prompt.completion.notice.as_deref(),
            Some("Completion failed: Permission denied (os error 13)"),
            "{input}"
        );
    }
}

#[test]
fn guest_text_never_pushes_the_keys_out_of_the_prompt() {
    use nook::directory_completion::{MAX_REASON, TRIMMED};
    use ratatui::{buffer::Buffer, layout::Rect};

    let (_guest, mut prompt) = listing_prompt("/", |_: &Path| names(&["a"]));
    // The longest reason a guest can have shown, posing as the prompt's
    // own keys.
    let posing: String = "Enter: delete   Ctrl+R: repair   "
        .chars()
        .cycle()
        .take(MAX_REASON)
        .collect();
    prompt.completion.notice = Some(format!(
        "Completion failed: cannot list /: {posing}{TRIMMED}"
    ));
    for (width, height) in [(40, 40), (60, 40), (104, 40), (40, 12), (30, 9)] {
        let area = Rect::new(0, 0, width, height);
        let mut buffer = Buffer::empty(area);
        prompt.render(" Entry directory ".into(), area, &mut buffer);
        let rows: Vec<String> = (0..height)
            .map(|y| (0..width).map(|x| buffer[(x, y)].symbol()).collect())
            .collect();
        let bottom = rows
            .iter()
            .rposition(|row| row.contains('└'))
            .expect("the popup's bottom border");
        assert!(
            rows[bottom - 1].contains("Tab: complete"),
            "{width}x{height}:\n{}",
            rows.join("\n")
        );
    }
}

#[test]
fn a_refused_question_reconnects_only_on_the_next_tab() {
    let (guest, mut prompt) = listing_prompt("/", |_: &Path| names(&["a"]));
    let limit = "Completion failed: the connection to the instance reached its limit. Tab again: reconnect.";
    guest.borrow_mut().fail_request = Some(limit.into());
    prompt.tab();
    prompt.poll();
    assert!(text(&prompt).contains(limit), "{}", text(&prompt));
    // The session is dropped, and nothing connects by itself however long
    // the prompt stays open.
    assert_eq!(guest.borrow().open, 0);
    for _ in 0..10 {
        prompt.poll();
    }
    assert_eq!(guest.borrow().connects, 1);
    // The next Tab connects afresh and completes.
    guest.borrow_mut().fail_request = None;
    prompt.tab();
    prompt.poll();
    assert_eq!(guest.borrow().connects, 2);
    assert_eq!(prompt.input, "/a/");
}

#[test]
fn a_stopped_instance_starts_on_the_second_tab_and_then_completes() {
    let (guest, mut prompt) = listing_prompt("/", |_: &Path| names(&["etc"]));
    guest.borrow_mut().refuse = Some(Unavailable::Stopped);
    press(&mut prompt, KeyCode::Tab);
    let shown = text(&prompt);
    assert!(shown.contains("Tab again: start it"), "{shown}");
    // The keys stay listed under the message.
    assert!(shown.contains("Enter: save   Esc: cancel"), "{shown}");
    // Typing keeps the offer; nothing starts until Tab.
    type_text(&mut prompt, "e");
    assert!(text(&prompt).contains("Tab again: start it"));
    assert!(guest.borrow().lifecycles.is_empty());
    press(&mut prompt, KeyCode::Tab);
    assert_eq!(guest.borrow().lifecycles.len(), 1);
    assert_eq!(guest.borrow().lifecycles[0].0, Lifecycle::Start);
    assert!(text(&prompt).contains("Starting the instance…"));
    // Typing goes on while it starts; Tab waits for it.
    type_text(&mut prompt, "t");
    press(&mut prompt, KeyCode::Tab);
    prompt.poll();
    assert_eq!(guest.borrow().lifecycles.len(), 1);
    assert_eq!(prompt.input, "/et");
    // Once it runs, the completion that was asked for happens.
    guest.borrow_mut().refuse = None;
    let sender = guest.borrow_mut().lifecycles.remove(0).1;
    sender.send(Ok(None)).unwrap();
    prompt.poll();
    prompt.poll();
    assert_eq!(prompt.input, "/etc/");
    assert!(prompt.completion.blocked.is_none());
    assert!(!text(&prompt).contains("stopped"));
}

#[test]
fn a_failed_start_says_why_and_a_start_warning_stays_shown() {
    let (guest, mut prompt) = listing_prompt("/", |_: &Path| names(&["a", "b"]));
    guest.borrow_mut().refuse = Some(Unavailable::Stopped);
    press(&mut prompt, KeyCode::Tab);
    press(&mut prompt, KeyCode::Tab);
    let (_, sender) = guest.borrow_mut().lifecycles.remove(0);
    sender
        .send(Err("sandbox startup failed; inspect journalctl -u x".into()))
        .unwrap();
    prompt.poll();
    assert!(text(&prompt).contains("Could not start the instance: sandbox startup failed"));
    // A worker that vanishes is a failure too, not a hang.
    press(&mut prompt, KeyCode::Tab);
    drop(guest.borrow_mut().lifecycles.remove(0));
    prompt.poll();
    assert!(text(&prompt).contains("Could not start the instance"));
    assert!(prompt.completion.bringing_up.is_none());
    // A start that warns completes, and the warning outlives the answer.
    press(&mut prompt, KeyCode::Tab);
    guest.borrow_mut().refuse = None;
    let (_, sender) = guest.borrow_mut().lifecycles.remove(0);
    sender.send(Ok(Some("recovery mode".into()))).unwrap();
    prompt.poll();
    prompt.poll();
    assert_eq!(candidates(&prompt), ["/a/", "/b/"]);
    assert!(text(&prompt).contains("recovery mode"));
}

#[test]
fn a_restart_needs_ctrl_r_twice_in_a_row() {
    let (guest, mut prompt) = listing_prompt("/", |_: &Path| names(&["etc"]));
    // Nothing to restart for: Ctrl+R does nothing.
    ctrl(&mut prompt, 'r');
    ctrl(&mut prompt, 'r');
    assert!(guest.borrow().lifecycles.is_empty());
    guest.borrow_mut().refuse = Some(Unavailable::NeedsRestart(
        "The instance runs a generation that cannot complete paths.".into(),
    ));
    press(&mut prompt, KeyCode::Tab);
    let shown = text(&prompt);
    assert!(
        shown.contains("cannot complete paths. Ctrl+R: restart"),
        "{shown}"
    );
    // Another Tab does not restart.
    press(&mut prompt, KeyCode::Tab);
    assert!(guest.borrow().lifecycles.is_empty());
    ctrl(&mut prompt, 'r');
    assert!(text(&prompt).contains("Press Ctrl+R again to restart n-test"));
    // Any other key withdraws the question.
    press(&mut prompt, KeyCode::Left);
    assert!(!text(&prompt).contains("Ctrl+R again"));
    ctrl(&mut prompt, 'r');
    ctrl(&mut prompt, 'r');
    assert_eq!(guest.borrow().lifecycles.len(), 1);
    assert_eq!(guest.borrow().lifecycles[0].0, Lifecycle::Restart);
    assert!(text(&prompt).contains("Restarting the instance…"));
    guest.borrow_mut().refuse = None;
    let (_, sender) = guest.borrow_mut().lifecycles.remove(0);
    sender.send(Ok(None)).unwrap();
    prompt.poll();
    prompt.poll();
    assert_eq!(prompt.input, "/etc/");
}

#[test]
fn a_failed_completion_explains_why_and_the_prompt_stays_usable() {
    let directory = tempfile::tempdir().unwrap();
    let profile = profile(directory.path());
    let stored = || profile.entry_directory("n-test").unwrap();
    type Setup = fn(&Shared);
    let failures: [(Setup, &str, bool); 5] = [
        (
            |guest| {
                guest.borrow_mut().refuse = Some(Unavailable::Failed(
                    "Completion failed: no pipes to the guest.".into(),
                ))
            },
            "no pipes to the guest",
            false,
        ),
        (
            |guest| {
                guest.borrow_mut().answer = Some(Box::new(|_: &Path| {
                    Err("Permission denied (os error 13)".into())
                }))
            },
            "Permission denied (os error 13)",
            true,
        ),
        (
            |guest| {
                guest.borrow_mut().events.push_back(GuestEvent::Ended(
                    "Completion failed: nk: something broke".into(),
                ))
            },
            "something broke",
            false,
        ),
        (
            |guest| guest.borrow_mut().fail_request = Some("Completion failed: broken pipe".into()),
            "broken pipe",
            false,
        ),
        (|_| (), "The guest did not answer within 10ms.", false),
    ];
    for (setup, reason, keeps_session) in failures {
        let guest = guest();
        setup(&guest);
        profile.set_entry_directory("n-test", Some("/etc")).unwrap();
        let mut prompt = DirectoryPrompt::open(
            &profile,
            &prompt(None, "").choice,
            connect(&guest),
            no_control(),
        )
        .unwrap();
        prompt.completion.timeout = Duration::from_millis(10);
        clear(&mut prompt);
        type_text(&mut prompt, "~/");
        prompt.tab();
        thread::sleep(Duration::from_millis(20));
        prompt.poll();
        assert_eq!(prompt.input, "~/", "{reason}");
        assert!(prompt.completion.pending.is_none(), "{reason}");
        let shown = text(&prompt);
        assert!(shown.contains(reason), "{reason}: {shown}");
        assert!(
            shown.contains("Tab: complete   Enter: save"),
            "{reason}: {shown}"
        );
        // A failed session is not kept for the next Tab; an error for one
        // directory leaves the session usable.
        assert_eq!(guest.borrow().open, usize::from(keeps_session), "{reason}");

        // Typing keeps working and clears the message.
        type_text(&mut prompt, "src");
        assert_eq!(prompt.input, "~/src");
        assert!(!text(&prompt).contains(reason), "{reason}");
        // Enter saves what was typed by hand.
        assert_eq!(
            prompt.save(&profile).unwrap(),
            "dev/n-test starts in ~/src",
            "{reason}"
        );
        assert_eq!(stored().as_deref(), Some("~/src"), "{reason}");
        assert_eq!(
            fs::read_to_string(directory.path().join("instances/n-test/entry-directory")).unwrap(),
            "~/src\n"
        );

        // Or Esc after a failure: dropping the prompt saves nothing.
        profile.set_entry_directory("n-test", Some("/etc")).unwrap();
        let guest = self::guest();
        setup(&guest);
        let mut cancelled =
            DirectoryPrompt::open(&profile, &prompt.choice, connect(&guest), no_control()).unwrap();
        cancelled.completion.timeout = Duration::from_millis(10);
        assert_eq!(cancelled.input, "/etc");
        clear(&mut cancelled);
        type_text(&mut cancelled, "/u");
        cancelled.tab();
        thread::sleep(Duration::from_millis(20));
        cancelled.poll();
        assert!(text(&cancelled).contains(reason), "{reason}");
        drop(cancelled);
        assert_eq!(stored().as_deref(), Some("/etc"), "{reason}");
    }
}

#[test]
fn common_prefixes_stop_at_the_first_difference() {
    assert_eq!(common_prefix(&["nix", "nixos"]), "nix");
    assert_eq!(common_prefix(&["a", "b"]), "");
    assert_eq!(common_prefix(&["ä", "äb"]), "ä");
    assert_eq!(common_prefix(&["äx", "äy"]), "ä");
    assert_eq!(common_prefix(&["é", "è"]), "");
    assert_eq!(common_prefix(&[]), "");
}

fn clear(prompt: &mut DirectoryPrompt) {
    ctrl(prompt, 'u');
}

#[test]
fn a_sandbox_without_completion_says_so_and_the_prompt_stays_usable() {
    let mut prompt = prompt_with(
        None,
        "/et",
        Box::new(|| {
            Box::new(|| {
                Some(Err(Unavailable::Failed(
                    "Directory completion is turned off for this sandbox.".into(),
                )))
            })
        }),
    );
    prompt.tab();
    assert_eq!(prompt.input, "/et");
    assert!(text(&prompt).contains("turned off"));
    type_text(&mut prompt, "c");
    assert_eq!(prompt.input, "/etc");
    assert!(!text(&prompt).contains("turned off"));
    assert_eq!(press(&mut prompt, KeyCode::Enter), Outcome::Save);
}

#[test]
fn completions_list_the_guest_directory_and_trust_none_of_its_names() {
    const HOME: &str = "/home/test";
    let home = Path::new(HOME);
    let asked = RefCell::new(Vec::new());
    let names = || {
        [
            "nixos",
            "nix",
            ".hidden",
            "..",
            "a/b",
            "esc\u{1b}[2J",
            "\u{202e}gpj.exe",
            "zero\u{200b}width",
            "line\u{2028}break",
            // Default-ignorable letters: they show as nothing.
            "nixos\u{3164}",
            "ni\u{115f}x",
            // Lossily decoded from bytes that are not UTF-8: no directory
            // has this name, so it is never offered.
            "nix\u{fffd}os",
            "",
            "nixos",
        ]
        .map(String::from)
        .to_vec()
    };
    let complete = |input: &str| match plan(home, input) {
        Plan::Candidates(candidates) => candidates,
        Plan::List(query) => {
            asked.borrow_mut().push(query.directory.clone());
            let names = offerable(names());
            query
                .matches(&names)
                .into_iter()
                .map(|index| query.candidate(&names[index]))
                .collect()
        }
    };

    assert_eq!(complete("/etc/ni"), ["/etc/nix/", "/etc/nixos/"]);
    assert_eq!(complete("/etc/."), ["/etc/.hidden/"]);
    assert_eq!(complete("/"), ["/nix/", "/nixos/"]);
    assert_eq!(complete("~/ni"), ["~/nix/", "~/nixos/"]);
    assert_eq!(complete("./ni"), ["./nix/", "./nixos/"]);
    assert_eq!(complete("ni"), ["nix/", "nixos/"]);
    assert_eq!(complete("/etc/nixos"), ["/etc/nixos/"]);
    assert_eq!(
        asked.take(),
        ["/etc", "/etc", "/", HOME, HOME, HOME, "/etc"].map(PathBuf::from)
    );
    // `..` and `~user` never reach the guest, and `~` needs no listing.
    assert_eq!(complete("~"), ["~/"]);
    for input in [
        "/etc/../", "~/../", "~root/", "~root", "/etc/..", "../", "..",
    ] {
        assert!(complete(input).is_empty(), "{input}");
    }
    assert!(asked.borrow().is_empty(), "{:?}", asked.borrow());
}
