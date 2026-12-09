//! The host reading whatever a hostile guest sends: no panic, no hang, every
//! record within the protocol's bounds, and nothing accepted that the
//! protocol does not allow.
#![no_main]

use libfuzzer_sys::fuzz_target;
use nook::directory_completion::{
    MALFORMED, MAX_REASON, Record, TRIMMED, encode_record, is_unsafe_to_show, read_record,
};

fuzz_target!(|data: &[u8]| {
    let mut input = data;
    loop {
        let before = input;
        let read = read_record(&mut input);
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
        // Canonical form: when nothing was lost in decoding (valid UTF-8, no
        // control characters, a message short enough to show whole), the
        // record encodes back to exactly the bytes it was read from. A
        // record accepted with more or other bytes than the protocol allows
        // fails here.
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
});
