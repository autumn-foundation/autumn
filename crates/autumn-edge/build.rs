//! Bakes the origin's asset map into the crate for the `ui` feature.
//!
//! `autumn build` writes the map that the origin binary gives and sets
//! `AUTUMN_EDGE_ASSET_MAP` to its path for the capsule build. This script
//! checks the map and copies it to `OUT_DIR/asset-map.txt`. With no variable,
//! the file is empty: the capsule has no map, and an `EdgeAssets` route falls
//! through to the origin.

use std::path::PathBuf;

/// The variable `autumn build` sets for the capsule build.
const ENV: &str = "AUTUMN_EDGE_ASSET_MAP";

fn main() {
    println!("cargo:rerun-if-env-changed={ENV}");
    let out = PathBuf::from(std::env::var_os("OUT_DIR").expect("cargo sets OUT_DIR"))
        .join("asset-map.txt");

    let text = match std::env::var_os(ENV) {
        Some(path) if std::env::var_os("CARGO_FEATURE_UI").is_some() => {
            let path = PathBuf::from(path);
            println!("cargo:rerun-if-changed={}", path.display());
            let text = std::fs::read_to_string(&path).unwrap_or_else(|err| {
                panic!("{ENV}={}: cannot read the asset map: {err}", path.display())
            });
            if let Err(err) = autumn_ui::assets::AssetMap::parse(&text) {
                panic!("{ENV}={}: {err}", path.display());
            }
            text
        }
        _ => String::new(),
    };
    std::fs::write(&out, text).unwrap_or_else(|err| panic!("write {}: {err}", out.display()));
}
