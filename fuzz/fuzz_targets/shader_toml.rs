#![no_main]

use libfuzzer_sys::fuzz_target;
use owld_core::shader::ShaderPack;

fuzz_target!(|data: &[u8]| {
    if let Ok(text) = std::str::from_utf8(data) {
        // Parsing is pure and must return an error, never panic, for any input.
        let _ = ShaderPack::from_toml_str(text);
    }
});
