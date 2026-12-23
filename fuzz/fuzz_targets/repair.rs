//! The start-up repair of a recording cut short (`mp4::repair`) on any file: it must return an
//! error for a damaged one, never panic, hang or run out of memory. With `panic = "abort"` a
//! panic there would end Obs Lite as it starts.

#![no_main]

use libfuzzer_sys::fuzz_target;

// Only the in-memory entry point is used here.
#[allow(dead_code)]
#[path = "../../src/mp4.rs"]
mod mp4;

fuzz_target!(|file: &[u8]| {
    let _ = mp4::repair_in_memory(file.to_vec());
});
