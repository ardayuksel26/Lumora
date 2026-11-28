//! Copies the FFmpeg runtime DLLs next to the build outputs so `cargo run` / `cargo test`
//! of any workspace binary that depends on this crate can find them.
use std::path::{Path, PathBuf};

fn main() {
    println!("cargo:rerun-if-env-changed=FFMPEG_DIR");
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let ffmpeg_dir = std::env::var_os("FFMPEG_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| manifest.join("../../third_party/ffmpeg"));
    let bin = ffmpeg_dir.join("bin");
    println!("cargo:rerun-if-changed={}", bin.display());
    // Cargo puts native link-search dirs on PATH for `cargo run` / `cargo test`, so the DLLs are
    // found there regardless of where cargo places executables (works with the new build-dir layout).
    println!("cargo:rustc-link-search=native={}", bin.display());
    let Ok(rd) = std::fs::read_dir(&bin) else {
        println!(
            "cargo:warning=FFmpeg bin dir not found at {} (run scripts/fetch-ffmpeg.ps1)",
            bin.display()
        );
        return;
    };
    let dlls: Vec<PathBuf> = rd
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            // Only what we link (avcodec, swscale, avutil) plus avcodec's own dependency (swresample).
            let n = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
            n.ends_with(".dll")
                && ["avcodec-", "avutil-", "swscale-", "swresample-"]
                    .iter()
                    .any(|pre| n.starts_with(pre))
        })
        .collect();

    // OUT_DIR = <target>/<profile>/build/<pkg>[-hash]/<hash>/out (layout differs between cargo
    // versions): the profile dir is the parent of the `build` ancestor.
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let Some(profile_dir) = out
        .ancestors()
        .find(|a| a.file_name().is_some_and(|n| n == "build"))
        .and_then(|b| b.parent())
    else {
        return;
    };
    for dir in [
        profile_dir.to_path_buf(),
        profile_dir.join("deps"),
        profile_dir.join("examples"),
    ] {
        if std::fs::create_dir_all(&dir).is_err() {
            continue;
        }
        for dll in &dlls {
            copy_if_needed(dll, &dir.join(dll.file_name().unwrap()));
        }
    }
}

fn copy_if_needed(src: &Path, dst: &Path) {
    let same = match (std::fs::metadata(src), std::fs::metadata(dst)) {
        (Ok(a), Ok(b)) => a.len() == b.len(),
        _ => false,
    };
    if !same && let Err(e) = std::fs::copy(src, dst) {
        println!("cargo:warning=could not copy {}: {e}", src.display());
    }
}
