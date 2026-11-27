//! Golden images for the five seed shader packs.
//!
//! Each pack is loaded through the public `ShaderPack` loader (so the shipped
//! TOML is validated exactly as the daemon validates it), compiled through the
//! real `ShaderProgram`, rendered at two sizes at t = 1 s with default params,
//! and compared against committed references under
//! `tests/golden/shaders/<id>/<width>x<height>.png`.
//!
//! Recording follows the repository convention (see `tests/transitions.rs`):
//! run with `OWLD_RECORD_GOLDEN=1` to write *missing* references, review the
//! PNGs, then commit them. Without the variable a missing reference fails.
//! Regenerating a changed pack means deleting its golden directory first.
//!
//! GPU-less machines skip cleanly: `HeadlessGpu::new` returns `Ok(None)` when no
//! adapter is available.

use std::path::{Path, PathBuf};
use std::time::Duration;

use owld_core::ShaderPack;
use owld_render::golden::GoldenImage;
use owld_render::gpu::HeadlessGpu;
use owld_render::shader::{ShaderProgram, render_preview};

const PACK_IDS: &[&str] = &["aurora", "particles", "plasma", "fluid", "matrix"];
const SIZES: &[(u32, u32)] = &[(320, 180), (640, 360)];
const FRAME_TIME: Duration = Duration::from_secs(1);

/// Per-channel maximum difference accepted at any single pixel.
///
/// The references are recorded on Mesa RADV and replayed on CI's lavapipe:
/// `sin`/`cos` and `fract` differ by a few ULP between drivers, and a shader
/// amplifies that through high frequency terms. 24/255 is far below anything a
/// human sees and far below a real visual regression (a moved band or a wrong
/// palette shifts whole regions).
const MAX_CHANNEL_TOLERANCE: u8 = 24;

/// Mean absolute difference over all RGBA channels.
///
/// Individual edge pixels may move by up to `MAX_CHANNEL_TOLERANCE`, but a
/// systemic change (different time, defaults, or colour pipeline) moves *many*
/// pixels; that shows up as a mean above 1/255 even when every pixel stays
/// under the per-pixel cap.
const MEAN_CHANNEL_TOLERANCE: f64 = 1.0;

fn packs_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/shaders")
}

fn golden_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden/shaders")
}

fn golden_path(id: &str, width: u32, height: u32) -> PathBuf {
    golden_root().join(id).join(format!("{width}x{height}.png"))
}

fn record_mode() -> bool {
    std::env::var_os("OWLD_RECORD_GOLDEN").is_some_and(|value| value != "0")
}

/// Luma standard deviation; a solid-colour frame would be ~0.
fn luma_stddev(pixels: &[u8]) -> f32 {
    let count = (pixels.len() / 4).max(1) as f32;
    let mut sum = 0.0_f32;
    let mut sum_sq = 0.0_f32;
    for pixel in pixels.chunks_exact(4) {
        let luma = 0.2126 * f32::from(pixel[0])
            + 0.7152 * f32::from(pixel[1])
            + 0.0722 * f32::from(pixel[2]);
        sum += luma;
        sum_sq += luma * luma;
    }
    let mean = sum / count;
    (sum_sq / count - mean * mean).max(0.0).sqrt()
}

fn compare(actual: &GoldenImage, expected: &GoldenImage, label: &str) {
    assert_eq!(
        (actual.width(), actual.height()),
        (expected.width(), expected.height()),
        "{label}: golden size mismatch"
    );

    let mut total = 0_u64;
    let mut max = 0_u8;
    for (left, right) in actual
        .pixels()
        .chunks_exact(4)
        .zip(expected.pixels().chunks_exact(4))
    {
        for channel in 0..4 {
            let delta = left[channel].abs_diff(right[channel]);
            total += u64::from(delta);
            max = max.max(delta);
        }
    }
    let mean = total as f64 / actual.pixels().len() as f64;

    assert!(
        max <= MAX_CHANNEL_TOLERANCE,
        "{label}: max channel difference {max} exceeds \
         {MAX_CHANNEL_TOLERANCE}; inspect the golden and re-record if the change is intended"
    );
    assert!(
        mean <= MEAN_CHANNEL_TOLERANCE,
        "{label}: mean channel difference {mean:.3} exceeds \
         {MEAN_CHANNEL_TOLERANCE}; the shader drifted systematically"
    );
}

#[test]
fn every_seed_pack_is_valid() {
    let mut seen = std::collections::BTreeSet::new();
    for id in PACK_IDS {
        let dir = packs_root().join(id);
        let pack =
            ShaderPack::load_dir(&dir).unwrap_or_else(|error| panic!("{}: {error}", dir.display()));

        assert_eq!(pack.id, *id, "pack id must match its directory");
        assert!(seen.insert(pack.id.clone()), "duplicate seed pack id {id}");
        assert!(!pack.name.trim().is_empty(), "{id}: empty name");
        assert!(!pack.version.trim().is_empty(), "{id}: empty version");
        assert_eq!(pack.author, "OWLD contributors", "{id}: author");
        assert_eq!(pack.license, "MIT", "{id}: license");
        assert!(!pack.entrypoint.trim().is_empty(), "{id}: entrypoint");
        assert_eq!(pack.fps_hint, Some(30), "{id}: fps_hint");
        assert!(
            (2..=5).contains(&pack.params.len()),
            "{id}: expected 2-5 params, found {}",
            pack.params.len()
        );
        pack.validate_values(&pack.defaults)
            .unwrap_or_else(|error| panic!("{id}: invalid defaults: {error}"));

        let source_path = dir.join("shader.wgsl");
        let source = std::fs::read_to_string(&source_path)
            .unwrap_or_else(|error| panic!("{}: {error}", source_path.display()));
        assert!(
            source.contains(&format!("fn {}", pack.entrypoint)),
            "{id}: shader.wgsl does not define `{}`",
            pack.entrypoint
        );
        assert!(
            source.contains("@binding(0)") && source.contains("@binding(1)"),
            "{id}: shader.wgsl must declare the builtins and params bindings"
        );
    }
}

#[test]
fn seed_pack_goldens_are_complete_once_recorded() {
    let mut expected = Vec::new();
    for id in PACK_IDS {
        for &(width, height) in SIZES {
            expected.push(golden_path(id, width, height));
        }
    }
    let present = expected.iter().filter(|path| path.exists()).count();
    if present == 0 {
        eprintln!("no seed-pack shader goldens recorded yet; run OWLD_RECORD_GOLDEN=1");
        return;
    }
    let missing: Vec<_> = expected
        .iter()
        .filter(|path| !path.exists())
        .map(|path| path.display().to_string())
        .collect();
    assert!(
        missing.is_empty(),
        "partial seed-pack golden set; missing:\n{}",
        missing.join("\n")
    );
}

#[test]
fn seed_packs_match_goldens() {
    let Some(gpu) = (match HeadlessGpu::new() {
        Ok(gpu) => gpu,
        Err(error) => panic!("device creation must not fail: {error}"),
    }) else {
        eprintln!("skipping: no wgpu adapter on this machine");
        return;
    };

    let record = record_mode();
    let mut recorded = Vec::new();

    for id in PACK_IDS {
        let dir = packs_root().join(id);
        let pack =
            ShaderPack::load_dir(&dir).unwrap_or_else(|error| panic!("{}: {error}", dir.display()));
        let source_path = dir.join("shader.wgsl");
        let source = std::fs::read_to_string(&source_path)
            .unwrap_or_else(|error| panic!("{}: {error}", source_path.display()));
        let layout = pack.uniform_layout();

        for &(width, height) in SIZES {
            let mut program = ShaderProgram::new(
                gpu.device(),
                gpu.queue(),
                &source,
                &pack.entrypoint,
                &layout,
            )
            .unwrap_or_else(|error| {
                panic!("{id} ({width}x{height}): shader must compile: {error}")
            });
            program
                .set_params(&pack.defaults)
                .unwrap_or_else(|error| panic!("{id}: defaults must be accepted: {error}"));

            let pixels = render_preview(
                gpu.device(),
                gpu.queue(),
                &mut program,
                width,
                height,
                FRAME_TIME,
            )
            .unwrap_or_else(|error| panic!("{id} ({width}x{height}): render failed: {error}"));

            let actual = GoldenImage::new(width, height, pixels)
                .unwrap_or_else(|error| panic!("{id}: bad preview buffer: {error}"));
            let label = format!("{id} ({width}x{height})");

            // A pack that silently renders a solid colour would still match a
            // golden recorded from that broken state, so check variance here.
            let stddev = luma_stddev(actual.pixels());
            assert!(
                stddev > 2.0,
                "{label}: degenerate frame (luma stddev {stddev:.2}); expected visible structure"
            );

            let path = golden_path(id, width, height);
            if record && !path.exists() {
                actual
                    .save_png(&path)
                    .unwrap_or_else(|error| panic!("{}: {error}", path.display()));
                recorded.push(path);
                continue;
            }

            let expected = GoldenImage::from_png(&path).unwrap_or_else(|error| {
                panic!(
                    "{}: missing or unreadable golden ({error}); \
                     run OWLD_RECORD_GOLDEN=1 cargo test -p owld-render --test shader_goldens",
                    path.display()
                )
            });
            compare(&actual, &expected, &label);
        }
    }

    if !recorded.is_empty() {
        eprintln!("recorded {} shader golden(s):", recorded.len());
        for path in recorded {
            eprintln!("  {}", path.display());
        }
    }
}
