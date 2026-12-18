//! Embeds the thumbnail decoder module named by `RUSTDRIVE_THUMBNAIL_MODULE` (an absolute
//! path to the `.wasm` built from `guest/`). The image and CI set it; without it the crate
//! builds with no module and the server runs with thumbnails off. A path that is set but
//! missing, or not a core WebAssembly module, fails the build, so an image never ships
//! without the module by accident.

use std::path::PathBuf;
use std::{env, fs};

const VAR: &str = "RUSTDRIVE_THUMBNAIL_MODULE";
const MAGIC: &[u8] = b"\0asm\x01\0\0\0";

fn main() {
    println!("cargo::rerun-if-env-changed={VAR}");
    println!("cargo::rustc-check-cfg=cfg(thumbnail_module)");
    let Some(path) = env::var_os(VAR).filter(|path| !path.is_empty()) else {
        return;
    };
    let path = PathBuf::from(path);
    println!("cargo::rerun-if-changed={}", path.display());
    let wasm = fs::read(&path)
        .unwrap_or_else(|err| panic!("{VAR}={}: cannot read it: {err}", path.display()));
    assert!(
        wasm.starts_with(MAGIC),
        "{VAR}={} is not a core WebAssembly module",
        path.display()
    );
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("cargo sets OUT_DIR"));
    fs::write(out.join("thumbnailer.wasm"), wasm).expect("OUT_DIR is writable");
    println!("cargo::rustc-cfg=thumbnail_module");
}
