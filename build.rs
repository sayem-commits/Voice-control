//! Build script: locate the native Vosk library for linking.
//!
//! The `vosk` crate emits no link search path of its own, so when the
//! `vosk-engine` feature is enabled we add one here. The library directory
//! is taken from `$VOSK_LIB_PATH` if set, otherwise `runtime/vosk-lib`
//! next to this manifest (populated by `scripts/get-runtime.ps1`, which
//! extracts `vosk-win64-0.3.45.zip`). That directory is git-ignored;
//! see docs/BUNDLING.md for the exact contents.

use std::env;
use std::path::{Path, PathBuf};

fn main() {
    println!("cargo:rerun-if-env-changed=VOSK_LIB_PATH");
    if env::var_os("CARGO_FEATURE_VOSK_ENGINE").is_none() {
        return;
    }

    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap_or_default());
    let lib_dir = env::var("VOSK_LIB_PATH")
        .map(PathBuf::from)
        .unwrap_or_else(|_| manifest_dir.join("runtime").join("vosk-lib"));

    println!("cargo:rerun-if-changed={}", lib_dir.display());

    // NOTE: cfg!(target_os) here would describe the *host*; use TARGET.
    let target = env::var("TARGET").unwrap_or_default();
    let lib_file = if target.contains("windows") {
        lib_dir.join("libvosk.lib")
    } else {
        lib_dir.join("libvosk.so")
    };

    if !lib_file.exists() {
        println!(
            "cargo:warning=libvosk not found at {} -- run scripts/get-runtime.ps1 \
             (PowerShell, Windows) to fetch vosk-win64-0.3.45, or set VOSK_LIB_PATH. \
             Linking will fail until the library is present.",
            lib_file.display()
        );
        return;
    }

    println!("cargo:rustc-link-search=native={}", lib_dir.display());
    // vosk-sys declares #[link(name = "libvosk")], so the import
    // library on disk is libvosk.lib; emitting -lvosk here would make
    // link.exe fail with LNK1181 (cannot open vosk.lib).
    println!("cargo:rustc-link-lib=libvosk");

    // Best effort (local `cargo run` convenience only; the installer and
    // the CI staging step copy the DLLs next to the exe authoritatively):
    // copy the MinGW runtime DLLs that ship with libvosk next to the
    // binary being built so `cargo run --release` works out of the box.
    let target_os = env::var("TARGET").unwrap_or_default();
    if target_os.contains("windows") {
        copy_dlls_next_to_binary(&lib_dir);
    }
}

fn copy_dlls_next_to_binary(lib_dir: &Path) {
    // OUT_DIR is <target>/<profile>/build/<pkg>-<hash>/out, so the
    // profile directory (where the exe lands) is three levels up.
    let out_dir = match env::var("OUT_DIR") {
        Ok(v) => PathBuf::from(v),
        Err(_) => return,
    };
    let profile_dir = match out_dir
        .parent()
        .and_then(|p| p.parent())
        .and_then(|p| p.parent())
    {
        Some(p) => p.to_path_buf(),
        None => return,
    };
    for name in [
        "libvosk.dll",
        "libgcc_s_seh-1.dll",
        "libstdc++-6.dll",
        "libwinpthread-1.dll",
    ] {
        let src = lib_dir.join(name);
        if src.exists() {
            let dst = profile_dir.join(name);
            let _ = std::fs::copy(&src, &dst);
        }
    }
}
