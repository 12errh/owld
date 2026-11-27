#![no_main]

//! Fuzz the TOML configuration parser.
//!
//! The daemon refuses to start on an invalid config, so a panic while parsing
//! user-controlled bytes is both a crash and a denial of service. Unknown keys
//! are hard errors by design; this target asserts only that every input —
//! valid UTF-8 or not — produces a `Result` rather than a panic.

use libfuzzer_sys::fuzz_target;
use owld_core::Config;

fuzz_target!(|data: &[u8]| {
    // TOML is text, but a file is bytes: a truncated edit can leave invalid
    // UTF-8 on disk. The daemon reads through `from_toml_str`, so lossy
    // conversion is the closest faithful input shape.
    let lossy = String::from_utf8_lossy(data);
    let _ = Config::from_toml_str(&lossy);

    // Also feed the exact bytes when they are valid UTF-8: lossy conversion can
    // turn `\xff` into U+FFFD and hide a parser path that a valid file reaches.
    if let Ok(text) = std::str::from_utf8(data) {
        let _ = Config::from_toml_str(text);
    }
});
