//! The guest serving whatever questions arrive, then end of file: its output
//! is whole records only, one per question at most, in order, each
//! answering its own question.
#![no_main]

use libfuzzer_sys::fuzz_target;
use nook::directory_completion::{MAX_FIELD, Record, encode_question, read_record, serve};
use std::{
    io::{self, Write},
    path::Path,
    sync::{Arc, Mutex},
};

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

fuzz_target!(|data: &[u8]| {
    let output = Shared::default();
    // Each listing echoes its question, so a record answering the wrong one
    // shows.
    serve(data, output.clone(), io::sink(), |path: &Path| {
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
    while let Some(record) = read_record(&mut input).expect("the guest wrote a malformed record") {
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
                assert_eq!(message, "Completion failed: invalid question");
            }
            Record::Cancelled => {
                assert!(accepted(question) && followed, "cancelled {question:?}");
            }
        }
        count += 1;
    }
    // Every question has its record, except perhaps the last one if
    // nothing followed it: its listing may still have been running at end
    // of file.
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
});
