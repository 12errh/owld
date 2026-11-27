//! Public-API test for the committed shader-pack fixture.

use std::path::PathBuf;

use owld_core::shader::{ParamValue, ShaderPack};

fn fixture() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("shader-pack")
}

#[test]
fn the_fixture_pack_loads_from_its_directory() {
    let pack = ShaderPack::load_dir(&fixture()).expect("fixture pack must load");
    assert_eq!(pack.id, "fixture-pack");
    assert_eq!(pack.entrypoint, "fs_main");
    assert_eq!(pack.fps_hint, Some(30));
    assert_eq!(pack.params.len(), 2);
    assert_eq!(pack.defaults["speed"], ParamValue::Float(1.0));
    assert_eq!(
        pack.defaults["tint"],
        ParamValue::Color([1.0, 0.5, 0.25, 1.0])
    );

    let layout = pack.uniform_layout();
    assert_eq!(layout.fields[0].offset, 0);
    assert_eq!(layout.fields[1].offset, 16);
    assert_eq!(layout.size, 32);
}
