//! Links the standalone `tor-embedded` staticlib into this cdylib on Android.
//!
//! tor-embedded is deliberately NOT a cargo dependency: it is its own
//! workspace with its own Cargo.lock, which keeps arti's dependency graph from
//! colliding with the zecnero stack. A path dependency would re-merge the
//! graphs and bring back the hmac/digest resolution failure. So we link the
//! prebuilt archive instead.
//!
//! Profile handling: prefers the archive matching this build's profile, then
//! falls back to the other. A release archive is always preferable, because
//! unoptimized arti is far slower to bootstrap. Both crates use the default
//! unwind strategy, so mixing profiles is safe.
//!
//! Desktop: returns immediately; tor_embedded_abi is cfg'd out anyway.

use std::env;
use std::path::PathBuf;

fn archive(manifest: &PathBuf, target: &str, profile: &str) -> PathBuf {
    manifest
        .join("tor-embedded")
        .join("target")
        .join(target)
        .join(profile)
        .join("libtor_embedded.a")
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");

    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if target_os != "android" {
        return;
    }

    let target = env::var("TARGET").expect("TARGET not set");
    let profile = env::var("PROFILE").unwrap_or_else(|_| "debug".into());
    let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());

    let order: [&str; 2] = if profile == "release" {
        ["release", "debug"]
    } else {
        ["debug", "release"]
    };

    for p in order {
        let lib = archive(&manifest, &target, p);
        if lib.exists() {
            if p != profile {
                println!(
                    "cargo:warning=tor-embedded: no '{}' archive for {}; using '{}'. Build one with: cd rust/tor-embedded && cargo build --target {} --{}",
                    profile, target, p, target, p
                );
            }
            let dir = lib.parent().unwrap();
            println!("cargo:rustc-link-search=native={}", dir.display());
            println!("cargo:rustc-link-lib=static=tor_embedded");
            println!("cargo:rerun-if-changed={}", lib.display());
            return;
        }
    }

    let want = archive(&manifest, &target, &profile);
    panic!(
        "\n\nmissing {}\n\nBuild the staticlib first (same shell, NDK env set):\n  cd rust/tor-embedded\n  cargo build --target {} --{}\n",
        want.display(),
        target,
        if profile == "release" { "release" } else { "" }
    );
}