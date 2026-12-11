//! The guest serving whatever questions arrive; the checks are
//! `nook::directory_completion::fuzz_checks::serve`.
#![no_main]

libfuzzer_sys::fuzz_target!(|data: &[u8]| {
    nook::directory_completion::fuzz_checks::serve(data);
});
