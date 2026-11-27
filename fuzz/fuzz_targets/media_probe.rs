#![no_main]

//! Fuzz the image probe/frame-length paths without a compositor.
//!
//! `owld_media::probe` and `owld_media::open` are the public entry points the
//! daemon uses for still and animated content (the architecture keeps
//! decode free of Wayland/wgpu precisely so this is possible). Input bytes are
//! written to a temporary file because the image crate is path-based.
//!
//! Extension choice matters: `.mp4` would send the probe through an external
//! ffprobe/GStreamer process, which is slow, machine-dependent, and not a
//! meaningful in-process fuzz surface. Video container parsing is exercised
//! by the recorded probe fixtures instead (crates/owld-media/tests/fixtures).

use libfuzzer_sys::fuzz_target;
use owld_media::{MediaConfig, open, probe};

const IMAGE_EXTENSIONS: [&str; 4] = ["gif", "png", "webp", "apng"];
const MAX_FRAMES_PER_INPUT: usize = 3;

fuzz_target!(|data: &[u8]| {
    let Some((&selector, payload)) = data.split_first() else {
        return;
    };

    // A fresh directory per input keeps a decoder from ever seeing a leftover
    // file, and `tempfile` removes it on drop (including after a caught panic).
    let Ok(dir) = tempfile::tempdir() else {
        return;
    };
    let extension = IMAGE_EXTENSIONS[usize::from(selector) % IMAGE_EXTENSIONS.len()];
    let path = dir.path().join(format!("fuzz.{extension}"));
    if std::fs::write(&path, payload).is_err() {
        return;
    }

    let config = MediaConfig::default();
    let _ = probe(&path, &config);

    if let Ok(mut decoder) = open(&path, &config) {
        // Bounded drain: a malformed frame count must never make the fuzzer
        // spin forever inside the decoder.
        for _ in 0..MAX_FRAMES_PER_INPUT {
            match decoder.next_frame() {
                Ok(Some(_)) => {}
                Ok(None) | Err(_) => break,
            }
        }
        let _ = decoder.stats();
        let _ = decoder.rewind();
    }
});
