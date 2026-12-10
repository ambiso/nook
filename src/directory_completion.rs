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
//! - `1\0<reason>\0\0` says why they could not be listed, without the
//!   path, which the host knows already,
//! - `2\0\0` answers a question that the next one cancelled.
//!
//! A name is never empty and never contains NUL, so records cannot run into
//! each other, and each record is written whole. Errors and cancellations are
//! also logged to stderr, one line each.
//!
//! The guest is untrusted: the host accepts only this shape, bounds every
//! field and record, decodes text lossily, and ends the session on anything
//! else; it also takes a record only for a question it has asked, and every
//! count is checked. Guest text is shown only without the characters that do
//! not show as themselves ([`is_unsafe_to_show`]): a reason longer than
//! [`MAX_REASON`] characters is cut and marked [`TRIMMED`], and the selector
//! offers no name containing one. A guest can still word a reason to mislead,
//! by design: it cannot change what any key does, and the prompt's own keys
//! keep a row that no other text reaches. The guest also owns the socket's
//! directory, so the host opens the socket without following links (see
//! [`connect`]).

use crate::entry_directory::valid_guest_path;
use rustix::{
    fs::{FileType, Mode, OFlags, ResolveFlags, fstat, openat2},
    net::{self, AddressFamily, SocketAddrUnix, SocketFlags, SocketType, socket_with},
};
use std::{
    fs::{self, File},
    io::{self, BufRead, BufReader, Read, Write},
    os::{fd::AsRawFd, unix::net::UnixStream},
    path::Path,
    sync::{Arc, Mutex, Weak},
    thread,
    time::{Duration, Instant},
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
pub const MAX_FIELD: usize = 4096;
/// Most names the host accepts in one record.
const MAX_NAMES: usize = 65_536;
/// Most bytes the host accepts for one record.
const MAX_RECORD: usize = 1 << 20;

pub const MALFORMED: &str = "Completion failed: the guest sent a malformed answer.";

/// Why the guest ends a session that reached the end of its count of
/// questions: answers match questions by counting, and past that they no
/// longer would. A user reads it in the guest's journal.
const LIMIT_REACHED: &str = "closing the completion connection: it reached its limit; the selector reconnects on the next Tab";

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

#[derive(Debug, Clone, PartialEq, Eq)]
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
        // Only a question that was asked is answered, so this never fails
        // before the count of questions asked does; check it anyway.
        let Some(answered) = self.answered.checked_add(1) else {
            self.close(LIMIT_REACHED);
            return;
        };
        // If the host is gone, stdin closes too, which ends the session.
        let _ = self.output.write_all(&encode_record(record));
        let _ = self.output.flush();
        if let Some(note) = note {
            let _ = writeln!(self.log, "nk: {note}");
        }
        self.answered = answered;
    }

    /// End the session early: nothing more is written, and the log says why.
    fn close(&mut self, reason: &str) {
        let _ = writeln!(self.log, "nk: {reason}");
        self.closed = true;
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
    serve_counting_from(0, input, output, log, list);
}

/// [`serve`], as if `counted` questions had been asked and answered before,
/// so tests can reach the end of the count.
fn serve_counting_from(
    counted: u64,
    input: impl Read,
    output: impl Write + Send + 'static,
    log: impl Write + Send + 'static,
    list: impl Fn(&Path) -> io::Result<Vec<String>> + Send + Sync + 'static,
) {
    let answers = Arc::new(Mutex::new(Answers {
        output,
        log,
        asked: counted,
        answered: counted,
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
        // Answers match questions by counting; past the end of the count
        // they no longer would. The host refuses to ask that many.
        let Some(number) = state.asked.checked_add(1) else {
            state.close(LIMIT_REACHED);
            return;
        };
        state.asked = number;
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
            // Only why crosses: the host knows which directory it asked
            // about, and a path repeated back could outgrow the field.
            let listing = list(Path::new(&directory)).map_err(|error| error.to_string());
            let Ok(mut state) = answers.lock() else {
                return;
            };
            // Cancelled meanwhile: its record has been written already.
            if state.asked == number && state.answered.checked_add(1) == Some(number) {
                let note = listing
                    .as_ref()
                    .err()
                    .map(|reason| format!("cannot list {directory}: {reason}"));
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

pub fn encode_record(record: &Record) -> Vec<u8> {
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
    // At most MAX_FIELD + 1; saturating all the same, so nothing can wrap.
    let limit = MAX_FIELD.min(*budget).saturating_add(1);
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
            Record::Listing(Err(printable(&message)))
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

/// Most characters of a guest's reason that are shown; a longer one is cut
/// there and marked with [`TRIMMED`]. An honest reason, an I/O error's text,
/// is far shorter, so only a misbehaving guest's reason is ever cut.
pub const MAX_REASON: usize = 200;
/// What marks a reason cut at [`MAX_REASON`].
pub const TRIMMED: &str = "… (trimmed)";

/// Whether `c` could disguise text from the guest instead of showing as
/// itself: controls (`Cc`), format characters (`Cf`: bidi overrides and
/// isolates, zero-width spaces and joiners, the byte order mark, invisible
/// tags, …), and the line and paragraph separators.
pub fn is_unsafe_to_show(c: char) -> bool {
    c.is_control()
        || matches!(
            u32::from(c),
            0x00AD
                | 0x0600..=0x0605
                | 0x061C
                | 0x06DD
                | 0x070F
                | 0x0890..=0x0891
                | 0x08E2
                | 0x180E
                | 0x200B..=0x200F
                | 0x2028..=0x202E
                | 0x2060..=0x2064
                | 0x2066..=0x206F
                | 0xFEFF
                | 0xFFF9..=0xFFFB
                | 0x110BD
                | 0x110CD
                | 0x13430..=0x1343F
                | 0x1BCA0..=0x1BCA3
                | 0x1D173..=0x1D17A
                | 0xE0001
                | 0xE0020..=0xE007F
        )
}

/// Guest text made safe to show: lossy UTF-8, nothing that does not show as
/// itself, and at most [`MAX_REASON`] characters, marked when cut.
fn printable(text: &[u8]) -> String {
    let kept: Vec<char> = String::from_utf8_lossy(text)
        .chars()
        .filter(|character| !is_unsafe_to_show(*character))
        .collect();
    match kept.get(..MAX_REASON) {
        Some(shown) if kept.len() > MAX_REASON => shown.iter().collect::<String>() + TRIMMED,
        _ => kept.into_iter().collect(),
    }
}

/// How long the selector keeps trying to connect to an instance: long
/// enough for one it has just started to boot and listen.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
/// How long to wait between two attempts.
const CONNECT_RETRY: Duration = Duration::from_millis(100);

/// Connect to the completion socket in `runtime`, an instance's host runtime
/// directory, within `timeout`.
///
/// The guest owns [`HOST_DIRECTORY`] inside it and could replace the socket
/// with a link to another host socket, such as the session bus: resolve it
/// beneath `runtime` without following any link, insist on a socket, and
/// connect through the opened file rather than its path.
///
/// The guest also decides when it accepts. Each attempt connects without
/// blocking, so a guest whose queue is full (or that never accepts) cannot
/// hold the caller past `timeout`. Until then, a socket that is not there
/// yet, not listening yet, or busy is tried again: an instance that has just
/// started may still be booting. Anything else fails at once.
///
/// It also stops once nobody holds `wanted`'s `Arc` any more: the caller
/// gave up waiting, as the selector does when its prompt closes.
pub fn connect(runtime: &Path, timeout: Duration, wanted: &Weak<()>) -> io::Result<UnixStream> {
    let deadline = Instant::now() + timeout;
    loop {
        if wanted.strong_count() == 0 {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "nobody waits for the connection any more",
            ));
        }
        let error = match connect_once(runtime) {
            Ok(stream) => return Ok(stream),
            Err(error) => error,
        };
        let why = match error.kind() {
            io::ErrorKind::NotFound => "its completion socket did not appear",
            io::ErrorKind::ConnectionRefused => "nothing listened on its completion socket",
            io::ErrorKind::WouldBlock => "the instance did not accept the connection",
            _ => return Err(error),
        };
        let now = Instant::now();
        if now >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!("{why} within {timeout:?}"),
            ));
        }
        thread::sleep(CONNECT_RETRY.min(deadline - now));
    }
}

/// One attempt of [`connect`], never waiting for the guest.
fn connect_once(runtime: &Path) -> io::Result<UnixStream> {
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
    let stream = socket_with(
        AddressFamily::UNIX,
        SocketType::STREAM,
        SocketFlags::CLOEXEC | SocketFlags::NONBLOCK,
        None,
    )?;
    // A full queue fails with EAGAIN instead of waiting for room in it.
    net::connect(
        &stream,
        &SocketAddrUnix::new(format!("/proc/self/fd/{}", socket.as_raw_fd()))?,
    )?;
    let stream = UnixStream::from(stream);
    // Connected: the session's own threads may wait on it from now on.
    stream.set_nonblocking(false)?;
    Ok(stream)
}

/// What the fuzz targets in `fuzz/fuzz_targets/` check for any input. The
/// tests also run every seed in `fuzz/seeds/` through them, so a seed, or a
/// failing input added there, is a regression test in every build. Built
/// only for tests and with the `fuzz-checks` feature, which `fuzz/` enables.
#[cfg(any(test, feature = "fuzz-checks"))]
pub mod fuzz_checks {
    use super::{
        MALFORMED, MAX_FIELD, MAX_REASON, Record, TRIMMED, encode_question, encode_record,
        is_unsafe_to_show,
    };
    use std::{
        io::{self, Write},
        path::Path,
        sync::{Arc, Mutex},
    };

    /// The host reading whatever a hostile guest sends: no panic, no hang,
    /// every record within the protocol's bounds, and nothing accepted that
    /// the protocol does not allow.
    pub fn read_record(data: &[u8]) {
        let mut input = data;
        loop {
            let before = input;
            let read = super::read_record(&mut input);
            let consumed = &before[..before.len() - input.len()];
            let record = match read {
                Ok(Some(record)) => record,
                Ok(None) => {
                    assert!(input.is_empty(), "ended before the end of the input");
                    return;
                }
                Err(reason) => {
                    assert_eq!(reason, MALFORMED);
                    return;
                }
            };
            assert!(!consumed.is_empty(), "a record from no bytes");
            let sent = match &record {
                Record::Listing(Ok(names)) => {
                    for name in names {
                        assert!(!name.is_empty() && !name.contains('\0'), "{name:?}");
                    }
                    record.clone()
                }
                Record::Listing(Err(message)) => {
                    let shown = message.as_str();
                    let most = MAX_REASON + TRIMMED.chars().count();
                    assert!(shown.chars().count() <= most, "{message:?}");
                    assert!(!shown.chars().any(is_unsafe_to_show), "{message:?}");
                    Record::Listing(Err(shown.to_owned()))
                }
                Record::Cancelled => record.clone(),
            };
            // Canonical form: when nothing was lost in decoding (valid UTF-8,
            // nothing unsafe to show, a message short enough to show whole),
            // the record encodes back to exactly the bytes it was read from.
            // A record accepted with more or other bytes than the protocol
            // allows fails here.
            let lossless = std::str::from_utf8(consumed).is_ok_and(|text| {
                !text.chars().any(|c| c != '\0' && is_unsafe_to_show(c))
                    && text
                        .split('\0')
                        .all(|field| field.chars().count() <= MAX_REASON)
            });
            if lossless {
                assert_eq!(
                    encode_record(&sent),
                    consumed,
                    "accepted {:?} as {record:?}",
                    String::from_utf8_lossy(consumed)
                );
            }
        }
    }

    #[derive(Clone, Default)]
    struct Shared(Arc<Mutex<Vec<u8>>>);

    impl Write for Shared {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().write(bytes)
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// Whether the guest accepts `question` (without its NUL).
    fn accepted(question: &[u8]) -> bool {
        question.len() <= MAX_FIELD
            && std::str::from_utf8(question)
                .is_ok_and(|path| encode_question(Path::new(path)).is_some())
    }

    /// The guest serving whatever questions arrive, then end of file: its
    /// output is whole records only, one per question at most, in order,
    /// each answering its own question.
    pub fn serve(data: &[u8]) {
        let output = Shared::default();
        // Each listing echoes its question, so a record answering the wrong
        // one shows.
        super::serve(data, output.clone(), io::sink(), |path: &Path| {
            Ok(vec![path.to_str().unwrap().to_owned()])
        });
        // `serve` has returned: nothing may be written from now on.
        let written = output.0.lock().unwrap().clone();

        // The complete questions, and where each ends in the input.
        let mut questions = Vec::new();
        let mut start = 0;
        for (end, _) in data.iter().enumerate().filter(|(_, byte)| **byte == 0) {
            questions.push((&data[start..end], end + 1));
            start = end + 1;
        }

        let mut input = &written[..];
        let mut count = 0;
        while let Some(record) =
            super::read_record(&mut input).expect("the guest wrote a malformed record")
        {
            let Some(&(question, end)) = questions.get(count) else {
                panic!("more records than questions: {record:?}");
            };
            // A later byte cancels a question still being listed.
            let followed = end < data.len();
            match &record {
                Record::Listing(Ok(names)) => {
                    assert!(accepted(question), "listed {question:?}");
                    assert_eq!(names, &[String::from_utf8(question.to_vec()).unwrap()]);
                }
                Record::Listing(Err(message)) => {
                    assert!(!accepted(question), "rejected {question:?}");
                    assert_eq!(message, "invalid question");
                }
                Record::Cancelled => {
                    assert!(accepted(question) && followed, "cancelled {question:?}");
                }
            }
            count += 1;
        }
        // Every question has its record, except perhaps the last one if
        // nothing followed it: its listing may still have been running at
        // end of file.
        let unsettled = questions
            .last()
            .is_some_and(|&(question, end)| end == data.len() && accepted(question));
        assert!(
            count + usize::from(unsettled) >= questions.len(),
            "{count} records for {} questions",
            questions.len()
        );
        assert_eq!(
            *output.0.lock().unwrap(),
            written,
            "written after end of file"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        ffi::OsStr,
        os::unix::ffi::OsStrExt,
        sync::mpsc,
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
                    "cannot list /root: denied".into()
                )))),
                Ok(None),
            ]
        );
        // The guest never sends an empty error message or a control character.
        let bytes = encode_record(&Record::Listing(Err("\x1b[2J".into())));
        assert_eq!(
            records(&bytes)[0],
            Ok(Some(Record::Listing(Err("[2J".into()))))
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
            Ok(Some(Record::Listing(Err("bad \u{fffd} byte".into()))))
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
        assert_eq!(read[0], Record::Listing(Err("invalid question".into())));
        // Only the reason crosses: the host knows which directory it asked about.
        assert_eq!(read[1], Record::Listing(Err("permission denied".into())));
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
    fn characters_that_do_not_show_as_themselves_are_unsafe() {
        let unsafe_ = [
            '\u{1b}',
            '\u{7f}',
            '\u{9b}',
            '\u{ad}',
            '\u{200b}',
            '\u{200d}',
            '\u{202e}',
            '\u{2066}',
            '\u{2069}',
            '\u{2028}',
            '\u{2029}',
            '\u{feff}',
            '\u{e0041}',
            // Default_Ignorable_Code_Point outside the format characters:
            // they show as nothing, though they are letters or marks.
            '\u{34f}',
            '\u{115f}',
            '\u{1160}',
            '\u{17b4}',
            '\u{180b}',
            '\u{180f}',
            '\u{3164}',
            '\u{fe0f}',
            '\u{ffa0}',
            '\u{fff0}',
            '\u{e0000}',
            '\u{e0100}',
        ];
        for c in unsafe_ {
            assert!(is_unsafe_to_show(c), "{c:?}");
        }
        for c in ['a', 'é', ' ', '😀', '/', '…', '\u{3000}', '\u{fffd}'] {
            assert!(!is_unsafe_to_show(c), "{c:?}");
        }
    }

    #[test]
    fn reasons_are_trimmed_only_past_the_limit_and_hide_nothing() {
        let read = |reason: &str| {
            let bytes = [b"1\0", reason.as_bytes(), b"\0\0"].concat();
            read_record(&mut &bytes[..])
        };
        let reason = |text: String| Ok(Some(Record::Listing(Err(text))));
        let exactly = "x".repeat(MAX_REASON);
        assert_eq!(read(&exactly), reason(exactly.clone()));
        assert_eq!(
            read(&format!("{exactly}y")),
            reason(format!("{exactly}{TRIMMED}"))
        );
        // Hidden characters go before counting: they can neither disguise
        // the text nor push it past the limit.
        assert_eq!(
            read("txt.\u{202e}exe\u{200b}\u{2028}\u{3164}!"),
            reason("txt.exe!".into())
        );
        let padded = format!("{exactly}{}", "\u{200b}".repeat(50));
        assert_eq!(read(&padded), reason(exactly));
    }

    #[test]
    fn honest_reasons_are_never_trimmed() {
        // An honest reason is an I/O error's text, at most about 70
        // characters for any Linux error number.
        for code in 0..200 {
            let reason = io::Error::from_raw_os_error(code).to_string();
            assert!(reason.chars().count() <= MAX_REASON / 2, "{reason}");
        }
    }

    #[test]
    fn every_fuzz_seed_passes_its_target_checks() {
        let seeds = Path::new(env!("CARGO_MANIFEST_DIR")).join("fuzz/seeds");
        type Check = fn(&[u8]);
        let targets: [(&str, Check); 2] = [
            ("read_record", fuzz_checks::read_record),
            ("serve", fuzz_checks::serve),
        ];
        for (target, check) in targets {
            let directory = seeds.join(target);
            let mut paths: Vec<_> = fs::read_dir(&directory)
                .unwrap_or_else(|error| panic!("cannot read {}: {error}", directory.display()))
                .map(|entry| entry.unwrap().path())
                .collect();
            paths.sort();
            assert!(!paths.is_empty(), "no seeds for {target}");
            for path in paths {
                // Shown with the failure, naming the seed.
                println!("{target}: {}", path.display());
                check(&fs::read(&path).unwrap());
            }
        }
    }

    #[test]
    fn an_error_for_the_longest_question_still_fits_its_record() {
        // The longest question the guest accepts. If its error repeated the
        // path, the field would outgrow what the host reads, and an honest
        // error would end the session as a malformed answer.
        let path = format!("/{}", "a".repeat(MAX_FIELD - 1));
        let (host, guest) = UnixStream::pair().unwrap();
        let output = guest.try_clone().unwrap();
        let server = thread::spawn(move || {
            serve(guest, output, io::sink(), |_: &Path| {
                Err(io::Error::from(io::ErrorKind::PermissionDenied))
            })
        });
        let mut writer = host.try_clone().unwrap();
        writer
            .write_all(&encode_question(Path::new(&path)).unwrap())
            .unwrap();
        let mut reader = BufReader::new(host);
        assert_eq!(
            read_record(&mut reader),
            Ok(Some(Record::Listing(Err("permission denied".into()))))
        );
        writer.shutdown(std::net::Shutdown::Both).unwrap();
        server.join().unwrap();
    }

    #[test]
    fn a_question_beyond_the_count_ends_the_session() {
        let (output, log) = (Shared::default(), Shared::default());
        let (questions, mut input) = io::pipe().unwrap();
        let server = {
            let (output, log) = (output.clone(), log.clone());
            thread::spawn(move || {
                serve_counting_from(u64::MAX - 1, questions, output, log, |_: &Path| {
                    Ok(vec!["nixos".into()])
                })
            })
        };
        // The last question that can be counted is answered.
        input.write_all(b"/etc\0").unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while records(&output.bytes()).len() < 2 && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(records(&output.bytes()), [listed(&["nixos"]), Ok(None)]);
        // The next one cannot be counted, so it cannot be answered in order:
        // the session ends, before end of file, and says why.
        input.write_all(b"/etc\0").unwrap();
        while !server.is_finished() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(1));
        }
        assert!(server.is_finished(), "still serving");
        server.join().expect("the count overflowed");
        assert_eq!(records(&output.bytes()), [listed(&["nixos"]), Ok(None)]);
        assert_eq!(
            log.text(),
            "nk: closing the completion connection: it reached its limit; the selector reconnects on the next Tab\n"
        );
    }

    #[test]
    fn an_answer_past_the_count_closes_instead_of_overflowing() {
        // Unreachable through `serve`: only asked questions are answered,
        // and asking stops at the end of the count first. Checked anyway.
        let (output, log) = (Shared::default(), Shared::default());
        let mut answers = Answers {
            output: output.clone(),
            log: log.clone(),
            asked: u64::MAX,
            answered: u64::MAX,
            current: String::new(),
            closed: false,
        };
        answers.answer(&Record::Cancelled, Some("cancelled /etc"));
        assert!(answers.closed);
        assert!(output.bytes().is_empty());
        let closing = "nk: closing the completion connection: it reached its limit; the selector reconnects on the next Tab\n";
        assert_eq!(log.text(), closing);
        // Closed: nothing more is written or logged.
        answers.answer(&Record::Cancelled, Some("cancelled /etc"));
        assert!(output.bytes().is_empty());
        assert_eq!(log.text(), closing);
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

    fn listening(directory: &Path) -> std::os::unix::net::UnixListener {
        fs::create_dir_all(directory.join(HOST_DIRECTORY)).unwrap();
        std::os::unix::net::UnixListener::bind(directory.join(HOST_DIRECTORY).join(SOCKET)).unwrap()
    }

    #[test]
    fn the_host_connects_to_the_socket_in_the_runtime_directory() {
        let runtime = tempfile::tempdir().unwrap();
        let listener = listening(runtime.path());
        let mut stream = wanted_connect(runtime.path(), CONNECT_TIMEOUT).unwrap();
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
        refused_at_once(runtime.path());
        // Nor a link in place of the directory.
        fs::remove_dir_all(&directory).unwrap();
        std::os::unix::fs::symlink(elsewhere.path().join(HOST_DIRECTORY), &directory).unwrap();
        refused_at_once(runtime.path());
        // Nor anything that is not a socket.
        fs::remove_file(&directory).unwrap();
        fs::create_dir_all(&directory).unwrap();
        fs::write(directory.join(SOCKET), "").unwrap();
        refused_at_once(runtime.path());
        // A socket that never appears is an error once the time is up.
        fs::remove_file(directory.join(SOCKET)).unwrap();
        let missing = wanted_connect(runtime.path(), Duration::from_millis(300)).unwrap_err();
        assert_eq!(missing.kind(), io::ErrorKind::TimedOut);
        assert_eq!(
            missing.to_string(),
            "its completion socket did not appear within 300ms"
        );
        other.set_nonblocking(true).unwrap();
        assert!(other.accept().is_err(), "the link was followed");
    }

    /// [`connect`] for a caller that waits for it all along.
    fn wanted_connect(runtime: &Path, timeout: Duration) -> io::Result<UnixStream> {
        let wanted = Arc::new(());
        connect(runtime, timeout, &Arc::downgrade(&wanted))
    }

    #[test]
    fn the_host_stops_trying_once_nobody_waits_for_the_connection() {
        // The socket never appears, and the selector closes the prompt.
        let runtime = tempfile::tempdir().unwrap();
        let wanted = Arc::new(());
        let weak = Arc::downgrade(&wanted);
        let (done, finished) = mpsc::channel();
        let path = runtime.path().to_owned();
        thread::spawn(move || {
            let _ = done.send(
                connect(&path, CONNECT_TIMEOUT, &weak)
                    .map(|_| ())
                    .map_err(|error| (error.kind(), error.to_string())),
            );
        });
        thread::sleep(Duration::from_millis(300));
        drop(wanted);
        let outcome = finished
            .recv_timeout(Duration::from_secs(2))
            .expect("connecting goes on though nobody waits for it");
        assert_eq!(
            outcome,
            Err((
                io::ErrorKind::Interrupted,
                "nobody waits for the connection any more".into()
            ))
        );
        // Nor does it start when nobody waited in the first place.
        let started = Instant::now();
        assert_eq!(
            connect(runtime.path(), CONNECT_TIMEOUT, &Weak::new())
                .unwrap_err()
                .kind(),
            io::ErrorKind::Interrupted
        );
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    /// What the guest put there is refused without waiting for anything.
    fn refused_at_once(runtime: &Path) {
        let started = Instant::now();
        assert!(wanted_connect(runtime, CONNECT_TIMEOUT).is_err());
        assert!(started.elapsed() < Duration::from_secs(5), "it was retried");
    }

    #[test]
    fn the_host_waits_for_a_socket_that_appears_later() {
        // A freshly started instance may still be booting.
        let runtime = tempfile::tempdir().unwrap();
        let path = runtime.path().to_owned();
        let late = thread::spawn(move || {
            thread::sleep(Duration::from_millis(300));
            let listener = listening(&path);
            listener.accept().unwrap()
        });
        let mut stream = wanted_connect(runtime.path(), CONNECT_TIMEOUT).unwrap();
        stream.write_all(b"/\0").unwrap();
        let (mut accepted, _) = late.join().unwrap();
        let mut question = [0; 2];
        accepted.read_exact(&mut question).unwrap();
        assert_eq!(&question, b"/\0");
    }

    /// A socket the guest listens on with a backlog of 0 and never accepts
    /// from, its one queued connection already taken.
    fn never_accepting(runtime: &Path) -> rustix::fd::OwnedFd {
        use rustix::net::{AddressFamily, SocketAddrUnix, SocketType, bind, listen, socket};
        fs::create_dir_all(runtime.join(HOST_DIRECTORY)).unwrap();
        let path = runtime.join(HOST_DIRECTORY).join(SOCKET);
        let listener = socket(AddressFamily::UNIX, SocketType::STREAM, None).unwrap();
        bind(&listener, &SocketAddrUnix::new(&path).unwrap()).unwrap();
        listen(&listener, 0).unwrap();
        let queued = UnixStream::connect(&path).unwrap();
        // Kept open by the leak: the queue stays full for the whole test.
        std::mem::forget(queued);
        listener
    }

    #[test]
    fn a_guest_that_never_accepts_cannot_hold_up_the_connection() {
        let runtime = tempfile::tempdir().unwrap();
        let _listener = never_accepting(runtime.path());
        let (done, finished) = mpsc::channel();
        let path = runtime.path().to_owned();
        thread::spawn(move || {
            let _ = done.send(
                wanted_connect(&path, Duration::from_secs(1))
                    .map(|_| ())
                    .map_err(|error| error.to_string()),
            );
        });
        let outcome = finished
            .recv_timeout(Duration::from_secs(10))
            .expect("connecting still waits for the guest to accept");
        assert_eq!(
            outcome,
            Err("the instance did not accept the connection within 1s".into())
        );
    }

    /// Property tests: random questions, cancellations, splits and ends of
    /// file on the guest's side, random answers and bytes on the host's. Each
    /// answer carries its question's path, so a record answering the wrong
    /// question shows.
    mod properties {
        use super::*;
        use proptest::{prelude::*, sample::Index};
        use std::sync::Condvar;

        const CASES: u32 = 64;
        const NAME: &str = "[-a-zA-Z0-9 ._~é😀]{0,12}";

        /// What a question asks: a directory listed at once, one whose
        /// listing hangs until released, or something the guest rejects.
        #[derive(Debug, Clone)]
        enum Kind {
            Fast(String),
            Slow,
            Invalid(Vec<u8>),
        }

        fn kind() -> impl Strategy<Value = Kind> {
            prop_oneof![
                3 => NAME.prop_map(Kind::Fast),
                2 => Just(Kind::Slow),
                1 => prop_oneof![
                    Just(b"relative".to_vec()),
                    Just(b"/a/../b".to_vec()),
                    Just(b"/caf\xe9".to_vec()),
                    Just(b"/new\nline".to_vec()),
                    Just(Vec::new()),
                    (0..16usize).prop_map(|extra| vec![b'/'; MAX_FIELD + 1 + extra]),
                ]
                .prop_map(Kind::Invalid),
            ]
        }

        /// The `k`-th question's bytes, ending in NUL, and its path if the
        /// guest accepts it.
        fn question(kind: &Kind, k: usize) -> (Vec<u8>, Option<String>) {
            let (mut bytes, path) = match kind {
                Kind::Fast(name) => {
                    let path = format!("/fast/{k}/n{name}");
                    (path.clone().into_bytes(), Some(path))
                }
                Kind::Slow => {
                    let path = format!("/slow/{k}");
                    (path.clone().into_bytes(), Some(path))
                }
                Kind::Invalid(bytes) => (bytes.clone(), None),
            };
            bytes.push(0);
            (bytes, path)
        }

        /// The record a question gets when it is not cancelled.
        fn answer(path: &Option<String>) -> Record {
            match path {
                Some(path) => Record::Listing(Ok(vec![path.clone()])),
                None => Record::Listing(Err("invalid question".into())),
            }
        }

        /// The guest's log for these records: one line for each cancelled
        /// question, naming it, and one for each rejected one.
        fn expected_log(records: &[Record], paths: &[Option<String>]) -> String {
            let mut log = String::new();
            for (record, path) in records.iter().zip(paths) {
                match (record, path) {
                    (Record::Cancelled, Some(path)) => log += &format!("nk: cancelled {path}\n"),
                    (Record::Listing(Err(_)), _) => log += "nk: invalid question\n",
                    _ => {}
                }
            }
            log
        }

        /// Holds the listing of `/slow/<k>` until `k` is released.
        #[derive(Default)]
        struct Gate {
            released: Mutex<usize>,
            changed: Condvar,
        }

        impl Gate {
            fn wait(&self, k: usize) {
                let mut released = self.released.lock().unwrap();
                while *released < k {
                    released = self.changed.wait(released).unwrap();
                }
            }

            fn release(&self, k: usize) {
                let mut released = self.released.lock().unwrap();
                *released = (*released).max(k);
                self.changed.notify_all();
            }
        }

        /// A guest whose listings echo the question, `/slow/<k>` only once
        /// released.
        struct Server {
            input: Option<io::PipeWriter>,
            output: Shared,
            log: Shared,
            gate: Arc<Gate>,
            server: Option<thread::JoinHandle<()>>,
        }

        impl Server {
            fn start() -> Self {
                let gate = Arc::new(Gate::default());
                let list = {
                    let gate = Arc::clone(&gate);
                    move |path: &Path| -> io::Result<Vec<String>> {
                        let path = path.to_str().unwrap().to_owned();
                        if let Some(k) = path.strip_prefix("/slow/") {
                            gate.wait(k.parse().unwrap());
                        }
                        Ok(vec![path])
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
                    gate,
                    server: Some(server),
                }
            }

            fn send(&mut self, bytes: &[u8]) {
                self.input.as_mut().unwrap().write_all(bytes).unwrap();
            }

            /// Every record so far; the output must hold nothing else.
            fn parsed(&self) -> Vec<Record> {
                let mut read = records(&self.output.bytes());
                assert_eq!(read.pop(), Some(Ok(None)), "malformed output");
                read.into_iter()
                    .map(|record| record.unwrap().unwrap())
                    .collect()
            }

            /// The records so far, once there are at least `count`.
            fn wait_for(&self, count: usize) -> Vec<Record> {
                let deadline = Instant::now() + Duration::from_secs(5);
                loop {
                    let read = self.parsed();
                    if read.len() >= count || Instant::now() > deadline {
                        return read;
                    }
                    thread::sleep(Duration::from_millis(1));
                }
            }

            /// End of file; returns once `serve` has.
            fn end(&mut self) {
                drop(self.input.take());
                self.server.take().unwrap().join().unwrap();
            }
        }

        impl Drop for Server {
            fn drop(&mut self) {
                self.gate.release(usize::MAX);
            }
        }

        #[derive(Debug, Clone)]
        enum Step {
            /// Ask a question; with `pause`, wait after its first byte,
            /// which alone cancels the question before it.
            Ask(Kind, bool),
            /// Wait for the pending listing, or, if it hangs, check that
            /// nothing answers it.
            Wait,
            /// Let every hanging listing so far finish.
            Release,
        }

        fn step() -> impl Strategy<Value = Step> {
            prop_oneof![
                4 => (kind(), any::<bool>()).prop_map(|(kind, pause)| Step::Ask(kind, pause)),
                2 => Just(Step::Wait),
                1 => Just(Step::Release),
            ]
        }

        /// Questions of each kind, one after another or several at once, each
        /// cancelling the one before at a different point of its listing:
        /// still hanging, released but not yet answered, or answered already.
        fn the_guest_answers_each_question_once_in_order(steps: &[Step]) {
            let mut guest = Server::start();
            let mut paths: Vec<Option<String>> = Vec::new();
            // What each question's record may be.
            let mut allowed: Vec<Vec<Record>> = Vec::new();
            // The question still being listed, and whether its listing hangs.
            let mut pending: Option<(usize, bool)> = None;
            // In the end every listing finishes and is waited for.
            for step in steps.iter().chain([&Step::Release, &Step::Wait]) {
                match step {
                    Step::Ask(kind, pause) => {
                        let cancels = pending.take();
                        if let Some((index, hangs)) = cancels {
                            allowed[index] = if hangs {
                                vec![Record::Cancelled]
                            } else {
                                // It may finish before the next byte arrives.
                                vec![answer(&paths[index]), Record::Cancelled]
                            };
                        }
                        let (bytes, path) = question(kind, paths.len() + 1);
                        if *pause {
                            guest.send(&bytes[..1]);
                            thread::sleep(Duration::from_millis(1));
                            guest.send(&bytes[1..]);
                        } else {
                            guest.send(&bytes);
                        }
                        // What cancels is the guest reading the byte, not
                        // sending it: until it has, a release could still let
                        // the hanging listing answer.
                        if let Some((index, true)) = cancels {
                            guest.wait_for(index + 1);
                        }
                        allowed.push(vec![answer(&path)]);
                        if path.is_some() {
                            pending = Some((paths.len(), matches!(kind, Kind::Slow)));
                        }
                        paths.push(path);
                    }
                    Step::Wait => match pending {
                        Some((index, false)) => {
                            guest.wait_for(index + 1);
                            pending = None;
                        }
                        Some((index, true)) => {
                            guest.wait_for(index);
                            thread::sleep(Duration::from_millis(5));
                            assert_eq!(guest.parsed().len(), index, "a hanging listing answered");
                        }
                        None => {}
                    },
                    Step::Release => {
                        guest.gate.release(paths.len());
                        if let Some((_, hangs)) = &mut pending {
                            *hangs = false;
                        }
                    }
                }
            }
            let records = guest.wait_for(paths.len());
            guest.end();
            thread::sleep(Duration::from_millis(5));
            assert_eq!(guest.parsed(), records, "written after end of file");
            assert_eq!(records.len(), paths.len(), "{records:?}");
            for (index, record) in records.iter().enumerate() {
                assert!(
                    allowed[index].contains(record),
                    "question {}: {record:?} is none of {:?}",
                    index + 1,
                    allowed[index]
                );
            }
            assert_eq!(guest.log.text(), expected_log(&records, &paths));
        }

        /// End of file anywhere: between questions, inside one, while a
        /// listing hangs or after it finished. The guest stops writing at
        /// once, even when a listing finishes later, and what it wrote
        /// before is whole records answering the questions in order.
        ///
        /// The input ends after `stop` questions and, with `inside`, partway
        /// into the next: a byte offset over the whole input would nearly
        /// always fall inside an overlong question.
        fn the_guest_writes_nothing_after_end_of_file(
            questions: &[(Kind, bool)],
            stop: Index,
            inside: Option<Index>,
        ) {
            let mut guest = Server::start();
            let asked: Vec<_> = questions
                .iter()
                .enumerate()
                .map(|(index, (kind, _))| question(kind, index + 1))
                .collect();
            let stop = stop.index(asked.len() + 1);
            let cut = asked[..stop]
                .iter()
                .map(|(bytes, _)| bytes.len())
                .sum::<usize>()
                + match (asked.get(stop), inside) {
                    // Never the whole question: that is the next stop.
                    (Some((bytes, _)), Some(inside)) => inside.index(bytes.len()),
                    _ => 0,
                };
            // Where each question ends in the input.
            let mut ends = Vec::new();
            let mut sent = 0;
            for ((bytes, path), (_, wait)) in asked.iter().zip(questions) {
                let take = bytes.len().min(cut - sent);
                guest.send(&bytes[..take]);
                sent += take;
                if take < bytes.len() {
                    break;
                }
                ends.push(sent);
                // Sometimes the listing finishes before the next question.
                if *wait && path.as_ref().is_some_and(|path| path.starts_with("/fast/")) {
                    guest.wait_for(ends.len());
                }
            }
            guest.end();
            let (output, log) = (guest.output.bytes(), guest.log.text());
            guest.gate.release(usize::MAX);
            thread::sleep(Duration::from_millis(10));
            assert_eq!(guest.output.bytes(), output, "written after end of file");
            assert_eq!(guest.log.text(), log, "logged after end of file");

            let records = guest.parsed();
            let complete = ends.len();
            assert!(records.len() <= complete, "{records:?}");
            for (index, record) in records.iter().enumerate() {
                let path = &asked[index].1;
                let followed = ends[index] < cut;
                let slow = path.as_ref().is_some_and(|path| path.starts_with("/slow/"));
                let allowed = match (path, followed) {
                    (None, _) => vec![answer(path)],
                    (Some(_), true) if slow => vec![Record::Cancelled],
                    (Some(_), true) => vec![answer(path), Record::Cancelled],
                    (Some(_), false) if slow => vec![],
                    (Some(_), false) => vec![answer(path)],
                };
                assert!(
                    allowed.contains(record),
                    "question {}: {record:?} is none of {allowed:?}",
                    index + 1
                );
            }
            // Only the last question, if nothing followed it, may be missing
            // its record: the byte after a question settles it.
            let unsettled =
                complete > 0 && ends[complete - 1] == cut && asked[complete - 1].1.is_some();
            assert!(
                records.len() + usize::from(unsettled) >= complete,
                "{records:?}"
            );
            let paths: Vec<_> = asked.into_iter().map(|(_, path)| path).collect();
            assert_eq!(log, expected_log(&records, &paths));
        }

        /// A record the guest may send.
        fn record() -> impl Strategy<Value = Record> {
            prop_oneof![
                prop::collection::vec("[^\\x00]{1,16}", 0..8)
                    .prop_map(|names| Record::Listing(Ok(names))),
                "[^\\x00]{0,40}".prop_map(|message| Record::Listing(Err(message))),
                Just(Record::Cancelled),
            ]
        }

        /// How the host reads a record the guest encoded.
        fn as_read(record: &Record) -> Record {
            match record {
                Record::Listing(Err(message)) => {
                    let message: String = message.chars().filter(|c| !c.is_control()).collect();
                    let message = if message.is_empty() {
                        "unknown error".into()
                    } else {
                        message
                    };
                    // What the guest sent, as the host shows it (no message here
                    // is long enough to be cut).
                    let shown = message.chars().filter(|c| !is_unsafe_to_show(*c)).collect();
                    Record::Listing(Err(shown))
                }
                record => record.clone(),
            }
        }

        /// What a hostile guest might send for one record: a status, real or
        /// not, and fields of any bytes (control characters, invalid UTF-8,
        /// empty ones that end the record early), sometimes not ended. Many
        /// parse, unlike bytes drawn one by one, so the bounds on what the
        /// host accepts are checked too, not only that it rejects.
        fn hostile_record() -> impl Strategy<Value = Vec<u8>> {
            let field = || {
                prop_oneof![
                    2 => Just(Vec::new()),
                    6 => prop::collection::vec(1..=255u8, 1..16),
                    // Around the longest reason shown.
                    1 => prop::collection::vec(1..=255u8, MAX_REASON - 10..MAX_REASON + 40),
                ]
            };
            let real = || {
                prop_oneof![
                    Just(b"0".to_vec()),
                    Just(b"1".to_vec()),
                    Just(b"2".to_vec())
                ]
            };
            let status = prop_oneof![
                3 => real(),
                // Almost a status: `0x`, `1\xff`, `20`.
                1 => (real(), prop::collection::vec(1..=255u8, 1..4))
                    .prop_map(|(status, extra)| [status, extra].concat()),
                1 => field(),
            ];
            (status, prop::collection::vec(field(), 0..4), any::<bool>()).prop_map(
                |(status, fields, ends)| {
                    let mut record = Vec::new();
                    for field in std::iter::once(status).chain(fields) {
                        record.extend(field);
                        record.push(0);
                    }
                    if ends {
                        record.push(0);
                    }
                    record
                },
            )
        }

        /// What the host should read from `bytes`, written from the module
        /// docs alone, for inputs too small to reach any bound: fields end
        /// in NUL; `0` and names until an empty field, `1` and one
        /// non-empty message and an empty field, `2` and an empty field.
        /// Anything else, or input ending inside a record, is malformed.
        fn reference(bytes: &[u8]) -> Vec<Result<Option<Record>, String>> {
            let mut fields: Vec<&[u8]> = bytes.split(|&byte| byte == 0).collect();
            // After the last NUL: a field that never ended.
            let unended = fields.pop().unwrap();
            let mut fields = fields.into_iter();
            let mut read = Vec::new();
            loop {
                let Some(status) = fields.next() else {
                    read.push(if unended.is_empty() {
                        Ok(None)
                    } else {
                        Err(MALFORMED.into())
                    });
                    return read;
                };
                let mut record = || -> Option<Record> {
                    match status {
                        b"0" => {
                            let mut names = Vec::new();
                            loop {
                                match fields.next()? {
                                    b"" => return Some(Record::Listing(Ok(names))),
                                    name => names.push(String::from_utf8_lossy(name).into_owned()),
                                }
                            }
                        }
                        b"1" => {
                            let message = fields.next().filter(|message| !message.is_empty())?;
                            fields.next().filter(|end| end.is_empty())?;
                            let kept: Vec<char> = String::from_utf8_lossy(message)
                                .chars()
                                .filter(|c| !is_unsafe_to_show(*c))
                                .collect();
                            let shown = if kept.len() > MAX_REASON {
                                kept[..MAX_REASON].iter().collect::<String>() + TRIMMED
                            } else {
                                kept.into_iter().collect()
                            };
                            Some(Record::Listing(Err(shown)))
                        }
                        b"2" => {
                            fields.next().filter(|end| end.is_empty())?;
                            Some(Record::Cancelled)
                        }
                        _ => None,
                    }
                };
                match record() {
                    Some(record) => read.push(Ok(Some(record))),
                    None => {
                        read.push(Err(MALFORMED.into()));
                        return read;
                    }
                }
            }
        }

        /// Valid records and then any bytes at all: the valid ones read back
        /// exactly, and the rest yields only bounded, printable records until
        /// end of file or the one error the host knows.
        fn the_host_reads_any_bytes_within_bounds(valid: &[Record], noise: &[u8]) {
            let mut input: Vec<u8> = valid.iter().flat_map(encode_record).collect();
            input.extend(noise);
            let read = records(&input);
            for (record, read) in valid.iter().zip(&read) {
                assert_eq!(read, &Ok(Some(as_read(record))));
            }
            // Accepting more than the protocol allows is a bug too, even
            // when what is accepted looks harmless.
            assert_eq!(
                read,
                reference(&input),
                "{:?}",
                String::from_utf8_lossy(&input)
            );
            for read in &read[valid.len()..] {
                match read {
                    Ok(Some(Record::Listing(Ok(names)))) => {
                        assert!(names.len() <= MAX_NAMES);
                        for name in names {
                            assert!(!name.is_empty() && !name.contains('\0'), "{name:?}");
                            assert!(name.chars().count() <= MAX_FIELD);
                        }
                    }
                    Ok(Some(Record::Listing(Err(message)))) => {
                        // May be empty: a message of only control characters
                        // is not empty on the wire.
                        let shown = message.as_str();
                        let most = MAX_REASON + TRIMMED.chars().count();
                        assert!(shown.chars().count() <= most, "{message:?}");
                        assert!(!shown.chars().any(is_unsafe_to_show), "{message:?}");
                    }
                    Ok(Some(Record::Cancelled)) | Ok(None) => {}
                    Err(reason) => assert_eq!(reason, MALFORMED),
                }
            }
        }

        proptest! {
            #![proptest_config(ProptestConfig::with_cases(CASES))]

            #[test]
            fn guest_answers_in_order_however_questions_cancel(
                steps in prop::collection::vec(step(), 1..16)
            ) {
                the_guest_answers_each_question_once_in_order(&steps);
            }

            #[test]
            fn guest_stops_at_end_of_file_wherever_it_falls(
                questions in prop::collection::vec((kind(), any::<bool>()), 0..8),
                stop in any::<Index>(),
                inside in proptest::option::of(any::<Index>()),
            ) {
                the_guest_writes_nothing_after_end_of_file(&questions, stop, inside);
            }
        }

        proptest! {
            // Pure and fast: many more cases than the tests that wait.
            #![proptest_config(ProptestConfig::with_cases(4096))]

            /// Records shaped closely enough that many parse, reaching the
            /// checks deep inside a record.
            #[test]
            fn host_reads_hostile_records_as_the_protocol_says(
                valid in prop::collection::vec(record(), 0..4),
                hostile in prop::collection::vec(hostile_record(), 0..8),
            ) {
                the_host_reads_any_bytes_within_bounds(&valid, &hostile.concat());
            }

            /// Plain random bytes: they rarely form a record, but reach
            /// what shaped ones never do (a NUL anywhere, any status).
            #[test]
            fn host_reads_random_bytes_as_the_protocol_says(
                valid in prop::collection::vec(record(), 0..4),
                noise in prop::collection::vec(any::<u8>(), 0..256),
            ) {
                the_host_reads_any_bytes_within_bounds(&valid, &noise);
            }
        }
    }
}
