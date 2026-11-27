# Fuzz targets

`cargo-fuzz` (libFuzzer) targets for the four byte-facing surfaces that are
reachable before or without a compositor:

| Target | Surface | Why it matters |
|---|---|---|
| `ipc_frame` | `owld_ipc::FrameDecoder` + `RequestFrame`/`ReplyFrame` | Any local peer can send bytes before `hello`; a panic is a remote DoS (TRD NFR-SEC-1, FR-CORE-6). |
| `config_toml` | `owld_core::Config::from_toml_str` | A malformed config must produce an error, never a panic while the daemon starts. |
| `media_probe` | `owld_media::probe` / `open` on still + animated images | Image bytes come from the user's library; decode paths are the largest unsafe-adjacent surface. Video containers are intentionally out of scope here because probing spawns an external ffprobe/GStreamer process (recorded fixtures cover that path instead). |
| `shader_toml` | `owld_core::shader` pack manifest parsing | New in P5: a third-party `shader.toml` must be rejected with a typed error, never a panic. |

The `fuzz/` crate is its own workspace root (like `app/src-tauri`), so
`cargo build`/`cargo test` at the repo root never pull libfuzzer or nightly.

## Setup

```sh
rustup toolchain install nightly
cargo install cargo-fuzz --locked
```

## Run (fuzz directory)

```sh
cd fuzz

cargo +nightly fuzz run ipc_frame     -- -max_total_time=60
cargo +nightly fuzz run config_toml   -- -max_total_time=60
cargo +nightly fuzz run media_probe   -- -max_total_time=60
```

`cargo fuzz` (with nightly as the default toolchain) is equivalent; the CI
workflow selects nightly first. Each command exits non-zero when a crash, OOM,
or timeout is found and writes the reproducer to `fuzz/artifacts/<target>/`.

Re-run a reproducer:

```sh
cargo +nightly fuzz run <target> fuzz/artifacts/<target>/crash-<hash>
```

## Corpora

Seeds live in `fuzz/corpus/<target>/` and are committed. They are small and
valid on purpose:

- `ipc_frame`: `hello` and `wallpaper.set` requests, a successful `hello`
  reply, an `NOT_FOUND` error reply, and one unterminated frame (the decoder
  must buffer it, not crash).
- `config_toml`: a minimal valid config and a governor/policy-heavy one.
- `media_probe`: the repository's 3-frame GIF and 1x1 PNG fixtures.

libFuzzer adds new inputs to these directories while running; the artifacts
directory is ignored by git.

## Stable-toolchain check

The targets themselves only need `libfuzzer-sys`, which builds on stable even
though running the fuzzer needs nightly instrumentation:

```sh
cd fuzz && cargo check
```

This is the compile gate CI uses before invoking `cargo fuzz`; it catches API
drift in the crates under test without a nightly build.
