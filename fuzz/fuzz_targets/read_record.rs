//! The host reading whatever a hostile guest sends; the checks are
//! `nook::directory_completion::fuzz_checks::read_record`.
#![no_main]

libfuzzer_sys::fuzz_target!(|data: &[u8]| {
    nook::directory_completion::fuzz_checks::read_record(data);
});
