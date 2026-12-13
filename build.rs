//! Compiles the engine's GLSL shaders to SPIR-V when `glslc` is installed,
//! so an edited shader takes effect on the next build. Without it, the
//! committed `.spv` files are used, so building needs no shader tools.

use std::path::Path;
use std::process::Command;

fn main() {
    let out = std::env::var("OUT_DIR").expect("cargo sets OUT_DIR");
    println!("cargo:rerun-if-changed=shaders");
    let has_glslc = Command::new("glslc").arg("--version").output().is_ok();
    let mut entries: Vec<_> = std::fs::read_dir("shaders")
        .expect("shaders folder")
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            matches!(
                p.extension().and_then(|e| e.to_str()),
                Some("vert" | "frag" | "comp")
            )
        })
        .collect();
    entries.sort();
    for src in entries {
        let name = src.file_name().unwrap().to_string_lossy().to_string();
        let committed = src.with_file_name(format!("{name}.spv"));
        let dst = Path::new(&out).join(format!("{name}.spv"));
        println!("cargo:rerun-if-changed={}", src.display());
        if has_glslc {
            let status = Command::new("glslc")
                .arg(&src)
                .arg("-o")
                .arg(&dst)
                .status()
                .expect("run glslc");
            if !status.success() {
                panic!("glslc failed on {}", src.display());
            }
            // A stale committed copy would break builds without glslc.
            if std::fs::read(&committed).ok() != std::fs::read(&dst).ok() {
                println!(
                    "cargo:warning={} differs from its source; copy the built one over it",
                    committed.display()
                );
            }
        } else {
            std::fs::copy(&committed, &dst)
                .unwrap_or_else(|e| panic!("{}: {e}", committed.display()));
        }
    }
}
