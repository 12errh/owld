#![no_main]

//! Fuzz the newline-delimited JSON framing and both message directions.
//!
//! The decoder is the only component that accepts bytes from an untrusted
//! peer before `hello`, so a panic here is a remote DoS against the daemon
//! (TRD NFR-SEC-1 / FR-CORE-6). Errors are expected and ignored; panics,
//! aborts, and unbounded buffering are what this target looks for.

use libfuzzer_sys::fuzz_target;
use owld_ipc::{FrameDecoder, ReplyFrame, RequestFrame};

fuzz_target!(|data: &[u8]| {
    // A socket delivers arbitrary chunk boundaries. 97 is deliberately not a
    // divisor of any interesting length, so frame tails get split.
    let mut decoder = FrameDecoder::new();
    for chunk in data.chunks(97) {
        if decoder.push(chunk).is_err() {
            break;
        }
        loop {
            match decoder.next_frame() {
                Ok(Some(line)) => {
                    // Either direction may arrive on this path; both must fail
                    // gracefully on garbage.
                    let _ = serde_json::from_slice::<RequestFrame>(&line);
                    let _ = serde_json::from_slice::<ReplyFrame>(&line);
                    let _ = owld_ipc::frame::decode::<serde_json::Value>(&line);
                }
                Ok(None) => break,
                Err(_) => break,
            }
        }
    }

    // Also exercise the write side with the exact envelope the daemon emits.
    let request = RequestFrame::new("fuzz", "hello", serde_json::json!({}));
    if let Ok(bytes) = owld_ipc::frame::encode(&request) {
        assert!(bytes.ends_with(b"\n"));
        let _ = owld_ipc::frame::decode::<RequestFrame>(&bytes[..bytes.len() - 1]);
    }
});
