//! Entry-directory completion inside a running guest.
//!
//! A sandbox with `directoryCompletion` gets a guest socket unit listening at
//! `/run/host/directory-completion/socket`, a directory the host bind-mounts
//! from the instance's runtime directory. Nothing runs until the selector
//! connects on the first Tab: each connection starts
//! `nk --directory-completion-bridge` as the guest user, with the connection
//! as its stdin and stdout, so it lists exactly what the guest user sees. The
//! connection stays open while the prompt does.
//!
//! Questions are guest paths, each ending in NUL. The NUL asks the question;
//! the first byte of the next question cancels the one still being listed.
//! End of file, wherever it falls, ends the session: nothing more is written,
//! and the guest's journal says why.
//!
//! Every question gets exactly one record, in order, so the k-th record
//! answers the k-th question. A record is a status, like an exit code, and
//! its fields, each ending in NUL; an empty field ends the record:
//!
//! - `0\0<name>\0…\0\0` lists the subdirectories,
//! - `1\0<message>\0\0` says why they could not be listed,
//! - `2\0\0` answers a question that the next one cancelled.
//!
//! A name is never empty and never contains NUL, so records cannot run into
//! each other, and each record is written whole. Errors and cancellations are
//! also logged to stderr, one line each.
//!
//! The guest is untrusted: the host accepts only this shape, bounds every
//! field and record, decodes text lossily, and ends the session on anything
//! else. The selector still filters every name before offering it. The guest
//! also owns the socket's directory, so the host opens the socket without
//! following links (see [`connect`]).

use crate::tui::completion::{GuestEvent as Event, Session};
use nook::entry_directory::valid_guest_path;
use rustix::fs::{FileType, Mode, OFlags, ResolveFlags, fstat, openat2};
use std::{
    fs::{self, File},
    io::{self, BufRead, BufReader, Read, Write},
    net::Shutdown,
    os::{fd::AsRawFd, unix::net::UnixStream},
    path::Path,
    sync::{Arc, Mutex, mpsc},
    thread,
};

/// The completion socket's directory, inside the instance's host runtime
/// directory; the guest sees it at `/run/host/directory-completion`. The
/// helper mounts it (`supervise.rs`), and `nix/directory-completion.nix`
/// listens there.
pub const HOST_DIRECTORY: &str = "directory-completion";
pub const SOCKET: &str = "socket";
/// The profile value of generations whose guest has the completion socket.
pub const PROFILE_FLAG: &str = "directoryCompletion";

/// Longest field either side accepts. Linux names have at most 255 bytes.
const MAX_FIELD: usize = 4096;
/// Most names the host accepts in one record.
const MAX_NAMES: usize = 65_536;
/// Most bytes the host accepts for one record.
const MAX_RECORD: usize = 1 << 20;

const MALFORMED: &str = "Completion failed: the guest sent a malformed answer.";

type Listing = std::result::Result<Vec<String>, String>;

/// The subdirectory names of `directory`, including symlinks to directories,
/// sorted. A missing directory has none. Names that are not UTF-8 are left
/// out: they could never be an entry directory.
pub fn list_directories(directory: &Path) -> io::Result<Vec<String>> {
    let entries = match fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut names = Vec::new();
    for entry in entries {
        let entry = entry?;
        let file_type = entry.file_type()?;
        let is_directory = file_type.is_dir()
            || (file_type.is_symlink() && fs::metadata(entry.path()).is_ok_and(|m| m.is_dir()));
        if is_directory && let Some(name) = entry.file_name().to_str() {
            names.push(name.to_owned());
        }
    }
    names.sort();
    Ok(names)
}

#[derive(Debug, PartialEq, Eq)]
pub enum Record {
    Listing(Listing),
    Cancelled,
}

// Guest side.

/// The guest's output, its log, and how many questions it has been asked and
/// has answered. Writing under one lock keeps records whole and in order.
struct Answers<W, L> {
    output: W,
    log: L,
    asked: u64,
    answered: u64,
    /// The question being listed, for the log.
    current: String,
    /// Set at end of file: nothing more is written.
    closed: bool,
}

impl<W: Write, L: Write> Answers<W, L> {
    fn answer(&mut self, record: &Record, note: Option<&str>) {
        if self.closed {
            return;
        }
        // If the host is gone, stdin closes too, which ends the session.
        let _ = self.output.write_all(&encode_record(record));
        let _ = self.output.flush();
        if let Some(note) = note {
            let _ = writeln!(self.log, "nk: {note}");
        }
        self.answered += 1;
    }
}

/// Serve completion questions from `input` until it ends, answering on
/// `output` and logging errors and cancellations to `log`. Each question is
/// listed on its own thread, so a listing that hangs does not block the next
/// question, which cancels it.
pub fn serve(
    input: impl Read,
    output: impl Write + Send + 'static,
    log: impl Write + Send + 'static,
    list: impl Fn(&Path) -> io::Result<Vec<String>> + Send + Sync + 'static,
) {
    let answers = Arc::new(Mutex::new(Answers {
        output,
        log,
        asked: 0,
        answered: 0,
        current: String::new(),
        closed: false,
    }));
    let list = Arc::new(list);
    // The question being read: its bytes, or `None` between questions.
    let mut question: Option<Vec<u8>> = None;
    let mut too_long = false;
    for byte in BufReader::new(input).bytes() {
        // A read error ends the session like end of file.
        let Ok(byte) = byte else {
            break;
        };
        let Ok(mut state) = answers.lock() else {
            return;
        };
        if question.is_none() {
            // The first byte of a question cancels the one still being listed.
            if state.answered < state.asked {
                let note = format!("cancelled {}", state.current);
                state.answer(&Record::Cancelled, Some(&note));
            }
            question = Some(Vec::new());
            too_long = false;
        }
        if byte != 0 {
            let bytes = question.get_or_insert_default();
            if bytes.len() < MAX_FIELD {
                bytes.push(byte);
            } else {
                too_long = true;
            }
            continue;
        }
        let bytes = question.take().unwrap_or_default();
        state.asked += 1;
        let number = state.asked;
        let Some(directory) = (!too_long).then(|| parse_question(&bytes)).flatten() else {
            // Every question is answered, or the host's count would drift.
            let error = Record::Listing(Err("invalid question".into()));
            state.answer(&error, Some("invalid question"));
            continue;
        };
        state.current.clone_from(&directory);
        drop(state);
        let (answers, list) = (Arc::clone(&answers), Arc::clone(&list));
        thread::spawn(move || {
            let listing = list(Path::new(&directory))
                .map_err(|error| format!("cannot list {directory}: {error}"));
            let Ok(mut state) = answers.lock() else {
                return;
            };
            // Cancelled meanwhile: its record has been written already.
            if state.asked == number && state.answered + 1 == number {
                let note = listing.as_ref().err().cloned();
                state.answer(&Record::Listing(listing), note.as_deref());
            }
        });
    }
    // End of file, wherever it falls: no more output, not even from a
    // listing that is still running.
    if let Ok(mut state) = answers.lock() {
        state.closed = true;
    }
}

pub fn encode_question(directory: &Path) -> Option<Vec<u8>> {
    let directory = valid_guest_path(directory)?;
    let mut question = directory.as_bytes().to_vec();
    question.push(0);
    Some(question)
}

fn parse_question(bytes: &[u8]) -> Option<String> {
    let directory = std::str::from_utf8(bytes).ok()?;
    valid_guest_path(Path::new(directory))?;
    Some(directory.to_owned())
}

fn encode_record(record: &Record) -> Vec<u8> {
    let mut fields: Vec<Vec<u8>> = Vec::new();
    match record {
        Record::Listing(Ok(names)) => {
            fields.push(b"0".to_vec());
            // Names are never empty and never contain NUL; check anyway, so
            // a name can never end the record early.
            fields.extend(
                names
                    .iter()
                    .filter(|name| !name.is_empty() && !name.contains('\0'))
                    .map(|name| name.as_bytes().to_vec()),
            );
        }
        Record::Listing(Err(message)) => {
            fields.push(b"1".to_vec());
            let message: String = message.chars().filter(|c| !c.is_control()).collect();
            fields.push(if message.is_empty() {
                b"unknown error".to_vec()
            } else {
                message.into_bytes()
            });
        }
        Record::Cancelled => fields.push(b"2".to_vec()),
    }
    let mut record = Vec::new();
    for field in fields {
        record.extend(field);
        record.push(0);
    }
    record.push(0);
    record
}

// Host side.

/// Read one field, bounded by `MAX_FIELD` and the record's remaining budget.
/// `None` means the input ended before the field started.
fn read_field(input: &mut impl BufRead, budget: &mut usize) -> Result<Option<Vec<u8>>, String> {
    let mut field = Vec::new();
    let limit = MAX_FIELD.min(*budget) + 1;
    let read = input
        .by_ref()
        .take(limit as u64)
        .read_until(0, &mut field)
        .map_err(|_| MALFORMED.to_owned())?;
    if read == 0 {
        return Ok(None);
    }
    // Too long, or the input ended inside the field.
    if field.pop() != Some(0) {
        return Err(MALFORMED.into());
    }
    *budget = budget.saturating_sub(read);
    Ok(Some(field))
}

fn required_field(input: &mut impl BufRead, budget: &mut usize) -> Result<Vec<u8>, String> {
    read_field(input, budget)?.ok_or_else(|| MALFORMED.to_owned())
}

/// Read one record. `Ok(None)` means the guest closed its output between
/// records; anything not shaped like a record is an error.
pub fn read_record(input: &mut impl BufRead) -> Result<Option<Record>, String> {
    let mut budget = MAX_RECORD;
    let Some(status) = read_field(input, &mut budget)? else {
        return Ok(None);
    };
    let record = match status.as_slice() {
        b"0" => {
            let mut names = Vec::new();
            loop {
                let name = required_field(input, &mut budget)?;
                if name.is_empty() {
                    break;
                }
                if names.len() == MAX_NAMES {
                    return Err(MALFORMED.into());
                }
                // Text from the guest may be anything; never fail on it.
                names.push(String::from_utf8_lossy(&name).into_owned());
            }
            Record::Listing(Ok(names))
        }
        b"1" => {
            let message = required_field(input, &mut budget)?;
            if message.is_empty() || !required_field(input, &mut budget)?.is_empty() {
                return Err(MALFORMED.into());
            }
            Record::Listing(Err(format!("Completion failed: {}", printable(&message))))
        }
        b"2" => {
            if !required_field(input, &mut budget)?.is_empty() {
                return Err(MALFORMED.into());
            }
            Record::Cancelled
        }
        _ => return Err(MALFORMED.into()),
    };
    Ok(Some(record))
}

/// Guest text made safe to show: lossy UTF-8, no control characters, short.
fn printable(text: &[u8]) -> String {
    String::from_utf8_lossy(text)
        .chars()
        .filter(|character| !character.is_control())
        .take(160)
        .collect()
}

/// Connect to the completion socket in `runtime`, an instance's host runtime
/// directory. The guest owns [`HOST_DIRECTORY`] inside it and could replace
/// the socket with a link to another host socket, such as the session bus:
/// resolve it beneath `runtime` without following any link, insist on a
/// socket, and connect through the opened file rather than its path.
pub fn connect(runtime: &Path) -> io::Result<UnixStream> {
    let runtime = File::open(runtime)?;
    let socket = openat2(
        &runtime,
        Path::new(HOST_DIRECTORY).join(SOCKET),
        OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
        ResolveFlags::BENEATH | ResolveFlags::NO_SYMLINKS | ResolveFlags::NO_MAGICLINKS,
    )?;
    if FileType::from_raw_mode(fstat(&socket)?.st_mode) != FileType::Socket {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "the completion socket is not a socket",
        ));
    }
    UnixStream::connect(format!("/proc/self/fd/{}", socket.as_raw_fd()))
}

/// A connection to the guest's completion bridge. Dropping it shuts down
/// the writing side, which ends the guest's session.
pub struct SocketSession {
    stream: UnixStream,
    asked: u64,
    events: mpsc::Receiver<Event>,
    ended: bool,
}

impl SocketSession {
    pub fn start(stream: UnixStream) -> io::Result<Self> {
        let reader = stream.try_clone()?;
        let (sender, events) = mpsc::channel();
        thread::spawn(move || {
            let mut reader = BufReader::new(reader);
            let mut question = 0;
            loop {
                let event = match read_record(&mut reader) {
                    Ok(Some(Record::Listing(listing))) => {
                        question += 1;
                        Event::Answer { question, listing }
                    }
                    Ok(Some(Record::Cancelled)) => {
                        question += 1;
                        continue;
                    }
                    Ok(None) => {
                        Event::Ended("Completion failed: the guest ended the session.".into())
                    }
                    Err(reason) => Event::Ended(reason),
                };
                let ended = matches!(event, Event::Ended(_));
                if sender.send(event).is_err() || ended {
                    // Stop reading; the guest ends once the selector shuts
                    // down its side.
                    let _ = reader.get_ref().shutdown(Shutdown::Read);
                    return;
                }
            }
        });
        Ok(Self {
            stream,
            asked: 0,
            events,
            ended: false,
        })
    }
}

impl Drop for SocketSession {
    fn drop(&mut self) {
        let _ = self.stream.shutdown(Shutdown::Both);
    }
}

impl Session for SocketSession {
    fn ask(&mut self, directory: &Path) -> Result<u64, String> {
        let question = encode_question(directory)
            .ok_or("Completion failed: the directory cannot be sent to the guest.")?;
        self.stream
            .write_all(&question)
            .and_then(|()| self.stream.flush())
            .map_err(|error| format!("Completion failed: {error}"))?;
        self.asked += 1;
        Ok(self.asked)
    }

    fn next_event(&mut self) -> Option<Event> {
        if self.ended {
            return None;
        }
        match self.events.try_recv() {
            Ok(event) => {
                self.ended = matches!(event, Event::Ended(_));
                Some(event)
            }
            Err(mpsc::TryRecvError::Empty) => None,
            Err(mpsc::TryRecvError::Disconnected) => {
                self.ended = true;
                Some(Event::Ended(
                    "Completion failed: the session stopped unexpectedly.".into(),
                ))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        ffi::OsStr,
        os::unix::ffi::OsStrExt,
        time::{Duration, Instant},
    };

    fn records(bytes: &[u8]) -> Vec<Result<Option<Record>, String>> {
        let mut input = bytes;
        let mut out = Vec::new();
        loop {
            let record = read_record(&mut input);
            let done = !matches!(record, Ok(Some(_)));
            out.push(record);
            if done {
                return out;
            }
        }
    }

    fn listed(names: &[&str]) -> Result<Option<Record>, String> {
        Ok(Some(Record::Listing(Ok(names
            .iter()
            .map(|name| name.to_string())
            .collect()))))
    }

    #[test]
    fn the_guest_lists_directories_and_links_to_them() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        for path in ["nixos", ".hidden", "with space"] {
            fs::create_dir(root.join(path)).unwrap();
        }
        // A valid Linux name that is not UTF-8 cannot be offered.
        fs::create_dir(root.join(OsStr::from_bytes(b"caf\xe9"))).unwrap();
        fs::write(root.join("file"), "").unwrap();
        std::os::unix::fs::symlink("nixos", root.join("linked")).unwrap();
        std::os::unix::fs::symlink("file", root.join("file-link")).unwrap();
        std::os::unix::fs::symlink("missing", root.join("dangling")).unwrap();
        assert_eq!(
            list_directories(root).unwrap(),
            [".hidden", "linked", "nixos", "with space"]
        );
        // A missing directory has no candidates; anything else is an error.
        assert!(list_directories(&root.join("missing")).unwrap().is_empty());
        assert!(list_directories(&root.join("file")).is_err());
    }

    #[test]
    fn questions_are_valid_guest_paths_ending_in_nul() {
        assert_eq!(
            encode_question(Path::new("/etc/my dir")).as_deref(),
            Some(&b"/etc/my dir\0"[..])
        );
        for invalid in ["relative", "/etc/../root", "/a\tb", "/a\nb"] {
            assert_eq!(encode_question(Path::new(invalid)), None, "{invalid:?}");
        }
        assert_eq!(
            encode_question(Path::new(OsStr::from_bytes(b"/caf\xe9"))),
            None
        );
        assert_eq!(parse_question(b"/etc/my dir"), Some("/etc/my dir".into()));
        for invalid in [&b"etc"[..], b"/etc/..", b"/caf\xe9", b"/a\nb", b""] {
            assert_eq!(parse_question(invalid), None, "{invalid:?}");
        }
    }

    #[test]
    fn records_round_trip_with_any_valid_name() {
        // Linux names may contain newlines and spaces; NUL framing keeps them.
        let names = vec!["nixos".into(), "with space".into(), "new\nline".into()];
        let mut bytes = encode_record(&Record::Listing(Ok(names.clone())));
        bytes.extend(encode_record(&Record::Cancelled));
        bytes.extend(encode_record(&Record::Listing(Ok(Vec::new()))));
        bytes.extend(encode_record(&Record::Listing(Err(
            "cannot list /root: denied".into(),
        ))));
        assert_eq!(
            bytes,
            b"0\0nixos\0with space\0new\nline\0\0\
              2\0\0\
              0\0\0\
              1\0cannot list /root: denied\0\0"
        );
        assert_eq!(
            records(&bytes),
            [
                Ok(Some(Record::Listing(Ok(names)))),
                Ok(Some(Record::Cancelled)),
                listed(&[]),
                Ok(Some(Record::Listing(Err(
                    "Completion failed: cannot list /root: denied".into()
                )))),
                Ok(None),
            ]
        );
        // The guest never sends an empty error message or a control character.
        let bytes = encode_record(&Record::Listing(Err("\x1b[2J".into())));
        assert_eq!(
            records(&bytes)[0],
            Ok(Some(Record::Listing(Err("Completion failed: [2J".into()))))
        );
    }

    #[test]
    fn untrusted_records_are_bounded_and_strictly_shaped() {
        let mut too_long = b"0\0".to_vec();
        too_long.extend(vec![b'x'; MAX_FIELD + 1]);
        too_long.extend(b"\0\0");
        let mut too_many = b"0\0".to_vec();
        for _ in 0..=MAX_NAMES {
            too_many.extend(b"a\0");
        }
        too_many.push(0);
        let mut too_big = b"0\0".to_vec();
        for _ in 0..=MAX_RECORD / 4000 {
            too_big.extend(vec![b'y'; 3999]);
            too_big.push(0);
        }
        too_big.push(0);
        for malformed in [
            &b"3\0\0"[..],
            b"00\0\0",
            b"+1\0x\0\0",
            b"ok\0\0",
            b"\0",
            b"1\0\0",
            b"1\0one\0two\0\0",
            b"2\0name\0\0",
            b"2\0",
            b"0\0name",
            b"0\0name\0",
            b"0",
            &too_long,
            &too_many,
            &too_big,
        ] {
            assert_eq!(
                read_record(&mut &malformed[..]),
                Err(MALFORMED.into()),
                "{:?}",
                String::from_utf8_lossy(&malformed[..malformed.len().min(40)])
            );
        }
    }

    #[test]
    fn text_that_is_not_utf8_is_decoded_lossily() {
        assert_eq!(
            read_record(&mut &b"0\0caf\xe9\0\0"[..]),
            Ok(Some(Record::Listing(Ok(vec!["caf\u{fffd}".into()]))))
        );
        assert_eq!(
            read_record(&mut &b"1\0bad \xff byte\0\0"[..]),
            Ok(Some(Record::Listing(Err(
                "Completion failed: bad \u{fffd} byte".into()
            ))))
        );
    }

    /// Output shared with the test, as the guest's stdout or stderr.
    #[derive(Clone, Default)]
    struct Shared(Arc<Mutex<Vec<u8>>>);

    impl Shared {
        fn bytes(&self) -> Vec<u8> {
            self.0.lock().unwrap().clone()
        }

        fn text(&self) -> String {
            String::from_utf8(self.bytes()).unwrap()
        }
    }

    impl Write for Shared {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().write(bytes)
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// A guest serving questions from a pipe, with listings that can hang.
    struct Guest {
        input: Option<io::PipeWriter>,
        output: Shared,
        log: Shared,
        release: mpsc::Sender<()>,
        server: Option<thread::JoinHandle<()>>,
    }

    impl Guest {
        fn start() -> Self {
            let (release, gate) = mpsc::channel::<()>();
            let gate = Mutex::new(gate);
            let list = move |path: &Path| -> io::Result<Vec<String>> {
                match path.to_str() {
                    // Hangs until released, like a stuck mount.
                    Some("/slow") => {
                        let _ = gate.lock().unwrap().recv();
                        Ok(vec!["late".into()])
                    }
                    Some("/denied") => Err(io::Error::from(io::ErrorKind::PermissionDenied)),
                    _ => Ok(vec!["nixos".into()]),
                }
            };
            let (output, log) = (Shared::default(), Shared::default());
            let (questions, input) = io::pipe().unwrap();
            let server = {
                let (output, log) = (output.clone(), log.clone());
                thread::spawn(move || serve(questions, output, log, list))
            };
            Self {
                input: Some(input),
                output,
                log,
                release,
                server: Some(server),
            }
        }

        fn send(&mut self, bytes: &[u8]) {
            self.input.as_mut().unwrap().write_all(bytes).unwrap();
        }

        /// The records so far, once there are at least `count`.
        fn records(&self, count: usize) -> Vec<Record> {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                let read: Vec<_> = records(&self.output.bytes())
                    .into_iter()
                    .map_while(|record| record.unwrap())
                    .collect();
                if read.len() >= count || Instant::now() > deadline {
                    return read;
                }
                thread::sleep(Duration::from_millis(1));
            }
        }

        fn end(&mut self) {
            drop(self.input.take());
            self.server.take().unwrap().join().unwrap();
        }
    }

    #[test]
    fn the_first_byte_of_a_question_cancels_the_one_being_listed() {
        let mut guest = Guest::start();
        guest.send(b"/slow\0");
        thread::sleep(Duration::from_millis(20));
        assert!(guest.records(0).is_empty());
        // Not even the whole next question is needed.
        guest.send(b"/");
        assert_eq!(guest.records(1), [Record::Cancelled]);
        assert_eq!(guest.log.text(), "nk: cancelled /slow\n");
        guest.send(b"etc\0");
        assert_eq!(
            guest.records(2),
            [Record::Cancelled, Record::Listing(Ok(vec!["nixos".into()]))]
        );
        // The cancelled listing finishing late adds nothing.
        guest.release.send(()).unwrap();
        thread::sleep(Duration::from_millis(20));
        assert_eq!(guest.records(2).len(), 2);
        guest.end();
    }

    #[test]
    fn every_question_is_answered_in_order_and_errors_are_logged() {
        let mut guest = Guest::start();
        let long = [vec![b'/'; MAX_FIELD + 10], vec![0]].concat();
        guest.send(b"garbage\0/denied\0");
        let read = guest.records(2);
        assert_eq!(
            read[0],
            Record::Listing(Err("Completion failed: invalid question".into()))
        );
        assert!(
            matches!(&read[1], Record::Listing(Err(reason)) if reason.contains("cannot list /denied")),
            "{read:?}"
        );
        // An empty or overlong question is answered too, so counts stay aligned.
        guest.send(b"\0");
        guest.send(&long);
        guest.send(b"/etc\0");
        let read = guest.records(5);
        assert_eq!(read.len(), 5);
        assert_eq!(read[4], Record::Listing(Ok(vec!["nixos".into()])));
        let log = guest.log.text();
        assert_eq!(log.lines().count(), 4, "{log}");
        assert!(
            log.starts_with("nk: invalid question\nnk: cannot list /denied: "),
            "{log}"
        );
        guest.end();
    }

    #[test]
    fn end_of_file_ends_the_session_without_further_output() {
        // In the middle of a listing: it may finish, but writes nothing.
        let mut guest = Guest::start();
        guest.send(b"/etc\0");
        guest.records(1);
        guest.send(b"/slow\0");
        guest.end();
        guest.release.send(()).unwrap();
        thread::sleep(Duration::from_millis(20));
        assert_eq!(guest.records(1).len(), 1);
        assert_eq!(records(&guest.output.bytes()).len(), 2);
        assert_eq!(guest.log.text(), "");

        // In the middle of a question.
        let mut guest = Guest::start();
        guest.send(b"/et");
        guest.end();
        assert!(guest.output.bytes().is_empty());
        assert_eq!(guest.log.text(), "");
    }

    /// A session with a fake guest on the other end of a socket pair. The
    /// guest gets its end and a channel for what it read.
    fn fake_guest(guest: impl FnOnce(UnixStream) + Send + 'static) -> SocketSession {
        let (host, far) = UnixStream::pair().unwrap();
        thread::spawn(move || guest(far));
        SocketSession::start(host).unwrap()
    }

    fn next(session: &mut SocketSession) -> Event {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(event) = session.next_event() {
                return event;
            }
            assert!(Instant::now() < deadline, "no event");
            thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn a_session_counts_records_to_match_answers_to_questions() {
        let (read, questions) = mpsc::channel();
        let mut session = fake_guest(move |mut guest| {
            let mut asked = vec![0; 11];
            guest.read_exact(&mut asked).unwrap();
            read.send(asked).unwrap();
            // The first was cancelled.
            guest.write_all(b"2\0\0").unwrap();
            guest.write_all(b"0\0nixos\0\0").unwrap();
            // Wait for the host to end the session.
            let _ = guest.read_to_end(&mut Vec::new());
        });
        assert_eq!(session.ask(Path::new("/slow")), Ok(1));
        assert_eq!(session.ask(Path::new("/etc")), Ok(2));
        // The cancelled first question produces no event.
        assert_eq!(
            next(&mut session),
            Event::Answer {
                question: 2,
                listing: Ok(vec!["nixos".into()])
            }
        );
        assert_eq!(questions.recv().unwrap(), b"/slow\0/etc\0");
        assert!(session.ask(Path::new("relative")).is_err());
    }

    #[test]
    fn dropping_a_session_ends_the_guest() {
        let (ended, done) = mpsc::channel();
        let session = fake_guest(move |mut guest| {
            let _ = guest.read_to_end(&mut Vec::new());
            ended.send(()).unwrap();
        });
        drop(session);
        done.recv_timeout(Duration::from_secs(5)).unwrap();
    }

    #[test]
    fn a_session_that_ends_or_misbehaves_says_why() {
        let mut ended = fake_guest(drop);
        assert_eq!(
            next(&mut ended),
            Event::Ended("Completion failed: the guest ended the session.".into())
        );
        assert_eq!(ended.next_event(), None);

        let mut malformed = fake_guest(|mut guest| {
            guest.write_all(b"what\0").unwrap();
            let _ = guest.read_to_end(&mut Vec::new());
        });
        assert_eq!(next(&mut malformed), Event::Ended(MALFORMED.into()));
    }

    #[test]
    fn the_bridge_answers_through_a_socket() {
        let (host, guest) = UnixStream::pair().unwrap();
        let output = guest.try_clone().unwrap();
        let server = thread::spawn(move || {
            serve(guest, output, io::sink(), |_: &Path| {
                Ok(vec!["nixos".into()])
            });
        });
        let mut session = SocketSession::start(host).unwrap();
        assert_eq!(session.ask(Path::new("/etc")), Ok(1));
        assert_eq!(
            next(&mut session),
            Event::Answer {
                question: 1,
                listing: Ok(vec!["nixos".into()])
            }
        );
        drop(session);
        server.join().unwrap();
    }

    fn listening(directory: &Path) -> std::os::unix::net::UnixListener {
        fs::create_dir_all(directory.join(HOST_DIRECTORY)).unwrap();
        std::os::unix::net::UnixListener::bind(directory.join(HOST_DIRECTORY).join(SOCKET)).unwrap()
    }

    #[test]
    fn the_host_connects_to_the_socket_in_the_runtime_directory() {
        let runtime = tempfile::tempdir().unwrap();
        let listener = listening(runtime.path());
        let mut stream = connect(runtime.path()).unwrap();
        stream.write_all(b"/\0").unwrap();
        let (mut accepted, _) = listener.accept().unwrap();
        let mut question = [0; 2];
        accepted.read_exact(&mut question).unwrap();
        assert_eq!(&question, b"/\0");
    }

    #[test]
    fn the_host_never_follows_a_link_the_guest_put_there() {
        // Another host socket the guest must not redirect the selector to.
        let elsewhere = tempfile::tempdir().unwrap();
        let other = listening(elsewhere.path());
        let runtime = tempfile::tempdir().unwrap();
        let directory = runtime.path().join(HOST_DIRECTORY);
        fs::create_dir_all(&directory).unwrap();
        std::os::unix::fs::symlink(
            elsewhere.path().join(HOST_DIRECTORY).join(SOCKET),
            directory.join(SOCKET),
        )
        .unwrap();
        assert!(connect(runtime.path()).is_err());
        // Nor a link in place of the directory.
        fs::remove_dir_all(&directory).unwrap();
        std::os::unix::fs::symlink(elsewhere.path().join(HOST_DIRECTORY), &directory).unwrap();
        assert!(connect(runtime.path()).is_err());
        // Nor anything that is not a socket.
        fs::remove_file(&directory).unwrap();
        fs::create_dir_all(&directory).unwrap();
        fs::write(directory.join(SOCKET), "").unwrap();
        assert!(connect(runtime.path()).is_err());
        // A missing socket is an error too.
        fs::remove_file(directory.join(SOCKET)).unwrap();
        assert!(connect(runtime.path()).is_err());
        other.set_nonblocking(true).unwrap();
        assert!(other.accept().is_err(), "the link was followed");
    }
}
