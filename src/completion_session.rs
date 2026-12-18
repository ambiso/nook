//! The selector's side of entry-directory completion: a session over the
//! guest's completion socket. The protocol itself, both sides of it, is
//! `nook::directory_completion`.

use crate::tui::completion::{GuestEvent as Event, Session};
use nook::directory_completion::{Record, encode_question, read_record};
use nook::landlock::{Mode, Rules, Target, restrict_quietly};
use std::{
    io::{self, BufReader, Write},
    net::Shutdown,
    os::unix::net::UnixStream,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    thread,
};

/// A connection to the guest's completion bridge. Dropping it shuts down
/// the writing side, which ends the guest's session.
pub struct SocketSession {
    stream: UnixStream,
    /// Questions asked, shared with the reader: a record beyond them answers
    /// a question the guest has not been asked, and ends the session.
    asked: Arc<AtomicU64>,
    events: mpsc::Receiver<Event>,
    /// To the thread that writes the questions.
    questions: mpsc::Sender<Vec<u8>>,
    ended: bool,
}

impl SocketSession {
    /// Reads the guest's records on a thread restricted with Landlock in
    /// `landlock` mode: it keeps only the socket and the channel back.
    pub fn start(stream: UnixStream, landlock: Mode) -> io::Result<Self> {
        Self::start_counting_from(0, stream, landlock)
    }

    /// [`Self::start`], as if `counted` questions had been asked and
    /// answered before, so tests can reach the end of the count.
    fn start_counting_from(counted: u64, stream: UnixStream, landlock: Mode) -> io::Result<Self> {
        let reader = stream.try_clone()?;
        let (sender, events) = mpsc::channel();
        // Questions are written on a thread of their own: a guest that reads
        // nothing fills the socket's buffer, and the write then waits for
        // it, never the selector. Dropping the session shuts the socket down,
        // which ends a write that waits.
        let (questions_sender, questions_receiver) = mpsc::channel::<Vec<u8>>();
        let mut writer = stream.try_clone()?;
        let writer_events = sender.clone();
        thread::spawn(move || {
            for question in questions_receiver {
                if let Err(error) = writer.write_all(&question).and_then(|()| writer.flush()) {
                    let _ = writer_events.send(Event::Ended(format!("Completion failed: {error}")));
                    return;
                }
            }
        });
        let asked = Arc::new(AtomicU64::new(counted));
        let questions = Arc::clone(&asked);
        thread::spawn(move || {
            // Only this thread parses guest records. The rest of the
            // selector later starts pkexec, so it cannot be restricted.
            if let Err(error) = restrict_quietly(
                Rules {
                    scope_signals: true,
                    ..Default::default()
                },
                Target::Thread,
                landlock,
                "directory completion",
            ) {
                let _ = sender.send(Event::Ended(format!("Completion failed: {error}")));
                let _ = reader.shutdown(Shutdown::Read);
                return;
            }
            let mut reader = BufReader::new(reader);
            // Records read so far, never more than the questions asked.
            let mut question = counted;
            loop {
                let event = match read_record(&mut reader) {
                    // Every record answers the next question, in order: one
                    // that has been asked, so the count cannot overflow
                    // before the selector's own count refuses a question.
                    Ok(Some(record)) => match question
                        .checked_add(1)
                        .filter(|next| *next <= questions.load(Ordering::SeqCst))
                    {
                        None => Event::Ended(
                            "Completion failed: the guest answered a question it was not asked."
                                .into(),
                        ),
                        Some(next) => {
                            question = next;
                            match record {
                                Record::Listing(listing) => Event::Answer { question, listing },
                                Record::Cancelled => continue,
                            }
                        }
                    },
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
            asked,
            events,
            questions: questions_sender,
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
        // Counted before it is sent: the answer may arrive before the write
        // returns. If writing fails, the selector drops the session; so it
        // does when the count is at its end, and the next session counts
        // from 0.
        let number = self
            .asked
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |asked| {
                asked.checked_add(1)
            })
            .ok()
            .and_then(|previous| previous.checked_add(1))
            .ok_or("Completion failed: the connection to the instance reached its limit. Tab again: reconnect.")?;
        // The writer only stops when a write failed; it says why in an event.
        self.questions
            .send(question)
            .map_err(|_| "Completion failed: the connection to the instance closed.")?;
        Ok(number)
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
    use nook::directory_completion::{MALFORMED, encode_record, serve};
    use std::{
        io::{BufRead, Read},
        time::{Duration, Instant},
    };

    /// A session with a fake guest on the other end of a socket pair. The
    /// guest gets its end and a channel for what it read.
    fn fake_guest(guest: impl FnOnce(UnixStream) + Send + 'static) -> SocketSession {
        let (host, far) = UnixStream::pair().unwrap();
        thread::spawn(move || guest(far));
        SocketSession::start(host, Mode::BestEffort).unwrap()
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
    fn a_question_beyond_the_count_is_refused() {
        let (host, mut guest) = UnixStream::pair().unwrap();
        let mut session =
            SocketSession::start_counting_from(u64::MAX - 1, host, Mode::BestEffort).unwrap();
        // The last question that can be counted is asked and answered.
        // Observe the queue directly so shutdown cannot discard a write before we check it.
        let (questions, queued) = mpsc::channel();
        session.questions = questions;
        assert_eq!(session.ask(Path::new("/etc")), Ok(u64::MAX));
        assert_eq!(queued.try_recv().unwrap(), b"/etc\0");
        guest.write_all(b"0\0nixos\0\0").unwrap();
        assert_eq!(
            next(&mut session),
            Event::Answer {
                question: u64::MAX,
                listing: Ok(vec!["nixos".into()])
            }
        );
        // The next one cannot be counted: refused, and never sent. The
        // selector drops a session whose question fails and starts a new one.
        assert_eq!(
            session.ask(Path::new("/home")),
            Err("Completion failed: the connection to the instance reached its limit. Tab again: reconnect.".into())
        );
        assert_eq!(queued.try_recv(), Err(mpsc::TryRecvError::Empty));
    }

    #[test]
    fn an_answer_before_its_question_ends_the_session() {
        let unasked = "Completion failed: the guest answered a question it was not asked.";
        // Before any question: it would otherwise be taken as the answer to
        // the first one, whatever that turns out to be.
        let mut early = fake_guest(|mut guest| {
            guest.write_all(b"0\0planted\0\0").unwrap();
            let _ = guest.read_to_end(&mut Vec::new());
        });
        assert_eq!(next(&mut early), Event::Ended(unasked.into()));
        assert_eq!(early.next_event(), None);

        // One record more than questions, the extra one ahead of the next.
        let (read, questions) = mpsc::channel();
        let mut ahead = fake_guest(move |mut guest| {
            let mut asked = vec![0; 5];
            guest.read_exact(&mut asked).unwrap();
            read.send(asked).unwrap();
            guest.write_all(b"0\0nixos\0\0").unwrap();
            guest.write_all(b"0\0planted\0\0").unwrap();
            let _ = guest.read_to_end(&mut Vec::new());
        });
        assert_eq!(ahead.ask(Path::new("/etc")), Ok(1));
        assert_eq!(questions.recv().unwrap(), b"/etc\0");
        assert_eq!(
            next(&mut ahead),
            Event::Answer {
                question: 1,
                listing: Ok(vec!["nixos".into()])
            }
        );
        assert_eq!(next(&mut ahead), Event::Ended(unasked.into()));
        assert_eq!(ahead.next_event(), None);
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
        let mut session = SocketSession::start(host, Mode::BestEffort).unwrap();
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

    #[test]
    fn a_guest_that_never_reads_cannot_hold_up_a_question() {
        // The guest accepts and then reads nothing, so the socket's buffer
        // fills up: asking must still return at once, and so must dropping
        // the session.
        let (host, guest) = UnixStream::pair().unwrap();
        let (done, finished) = mpsc::channel();
        thread::spawn(move || {
            let mut session = SocketSession::start(host, Mode::BestEffort).unwrap();
            let long = format!("/{}", "directory/".repeat(400));
            // About 4 MB, far more than a socket buffers.
            for _ in 0..1000 {
                if session.ask(Path::new(&long)).is_err() {
                    break;
                }
            }
            drop(session);
            let _ = done.send(());
        });
        finished
            .recv_timeout(Duration::from_secs(10))
            .expect("asking waits for the guest to read");
        drop(guest);
    }

    /// Property tests: answers written in pieces while the host is still
    /// asking. Each answer carries its question's path, so an answer
    /// matched to the wrong question shows.
    mod properties {
        use super::*;
        use proptest::prelude::*;

        const NAME: &str = "[-a-zA-Z0-9 ._~é😀]{0,12}";

        #[derive(Debug, Clone, Copy)]
        enum Reply {
            List,
            Fail,
            Cancel,
        }

        /// A guest answering every question as told, each record written in
        /// pieces of the given sizes, so records straddle the host's reads.
        /// Several questions may be asked before any answer, and answers may
        /// arrive while the host is still asking.
        fn the_host_matches_each_answer_to_its_question(
            questions: &[(String, Reply, bool)],
            pieces: Vec<usize>,
        ) {
            let replies: Vec<Reply> = questions.iter().map(|(_, reply, _)| *reply).collect();
            let mut session = fake_guest(move |guest| {
                let mut reader = BufReader::new(guest.try_clone().unwrap());
                let mut writer = guest;
                let mut pieces = pieces.into_iter().cycle();
                for reply in replies {
                    let mut question = Vec::new();
                    if reader.read_until(0, &mut question).unwrap_or(0) == 0 {
                        return;
                    }
                    question.pop();
                    let path = String::from_utf8(question).unwrap();
                    let record = match reply {
                        Reply::List => Record::Listing(Ok(vec![path])),
                        Reply::Fail => Record::Listing(Err(format!("cannot list {path}"))),
                        Reply::Cancel => Record::Cancelled,
                    };
                    let bytes = encode_record(&record);
                    let mut rest = &bytes[..];
                    while !rest.is_empty() {
                        let size = pieces.next().unwrap().min(rest.len());
                        if writer.write_all(&rest[..size]).is_err() {
                            return;
                        }
                        rest = &rest[size..];
                        thread::yield_now();
                    }
                }
                let _ = reader.read_to_end(&mut Vec::new());
            });
            let path = |k: usize, name: &str| format!("/q/{k}/n{name}");
            let mut events = Vec::new();
            for (index, (name, _, poll)) in questions.iter().enumerate() {
                assert_eq!(
                    session.ask(Path::new(&path(index + 1, name))),
                    Ok(index as u64 + 1)
                );
                if *poll {
                    events.extend(std::iter::from_fn(|| session.next_event()));
                }
            }
            let expected: Vec<Event> = questions
                .iter()
                .enumerate()
                .filter_map(|(index, (name, reply, _))| {
                    let path = path(index + 1, name);
                    let listing = match reply {
                        Reply::List => Ok(vec![path]),
                        Reply::Fail => Err(format!("cannot list {path}")),
                        Reply::Cancel => return None,
                    };
                    Some(Event::Answer {
                        question: index as u64 + 1,
                        listing,
                    })
                })
                .collect();
            while events.len() < expected.len() {
                events.push(next(&mut session));
            }
            thread::sleep(Duration::from_millis(5));
            assert_eq!(session.next_event(), None);
            assert_eq!(events, expected);
        }

        proptest! {
            #![proptest_config(ProptestConfig::with_cases(64))]

            #[test]
            fn host_matches_answers_to_questions(
                questions in prop::collection::vec(
                    (
                        NAME,
                        prop_oneof![Just(Reply::List), Just(Reply::Fail), Just(Reply::Cancel)],
                        any::<bool>(),
                    ),
                    1..16,
                ),
                pieces in prop::collection::vec(1..8usize, 1..16),
            ) {
                the_host_matches_each_answer_to_its_question(&questions, pieces);
            }
        }
    }
}
