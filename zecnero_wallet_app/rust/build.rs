//! Links the standalone `tor-embedded` staticlib into this cdylib.
//!
//! tor-embedded is deliberately NOT a cargo dependency: it is its own
//! workspace with its own Cargo.lock, which keeps arti's dependency graph from
//! colliding with the zecnero stack. A path dependency would re-merge the
//! graphs and bring back the hmac/digest resolution failure. So we link the
//! prebuilt archive instead.
//!
//! All platforms now use in-process Tor (the external arti.exe binary was
//! removed in Dec 2026): Android links the NDK-built archives, and every
//! desktop platform links its own host build of the same crate.
//!
//! Search order: a host build puts the archive under target/<profile>; a
//! cross build (Android, and any future --target desktop cross) puts it under
//! target/<triple>/<profile>. Within a location, prefer the archive matching
//! this build's profile, falling back to the other profile, because a
//! release archive is always preferable (unoptimized arti bootstraps slowly).
//! Both crates use the default unwind strategy, so mixing profiles is safe.

use std::env;
use std::path::PathBuf;

/// The archive file name per target OS family. MSVC names its static libraries
/// *.lib; everyone else uses lib*.a (MinGW, Linux, Apple, Android).
fn archive_name(target_os: &str) -> &'static str {
    if target_os == "windows" {
        "tor_embedded.lib"
    } else {
        "libtor_embedded.a"
    }
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=tor-embedded/src");
    println!("cargo:rerun-if-changed=tor-embedded/Cargo.toml");

    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let target = env::var("TARGET").unwrap_or_default();
    let profile = env::var("PROFILE").unwrap_or_else(|_| "debug".into());
    let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let name = archive_name(&target_os);

    // Location 1: host build (no --target: artifact sits directly in
    // target/<profile>). Location 2: cross build.
    let locations = [
        ("host", manifest.join("tor-embedded").join("target")),
        (
            "cross",
            manifest.join("tor-embedded").join("target").join(&target),
        ),
    ];

    let order: [&str; 2] = if profile == "release" {
        ["release", "debug"]
    } else {
        ["debug", "release"]
    };

    for (kind, base) in locations {
        for p in order {
            let lib = base.join(p).join(name);
            if lib.exists() {
                if p != profile {
                    println!(
                        "cargo:warning=tor-embedded: no '{profile}' {kind} archive; using '{p}'. Build one with: cd rust/tor-embedded && cargo build --target {target} {opt}",
                        opt = if profile == "release" { "--release" } else { "" }
                    );
                }
                let dir = lib.parent().unwrap();
                println!("cargo:rustc-link-search=native={}", dir.display());
                println!("cargo:rustc-link-lib=static=tor_embedded");
                println!("cargo:rerun-if-changed={}", lib.display());
                return;
            }
        }
    }

    panic!(
        "\n\nmissing {} ({} {} build)\n\nBuild the staticlib first:\n  cd rust/tor-embedded\n  cargo build --target {target} {opt}\n",
        manifest
            .join("tor-embedded")
            .join("target")
            .join(&target)
            .join(&profile)
            .join(name)
            .display(),
        profile,
        target_os,
        opt = if profile == "release" { "--release" } else { "" }
    );
}

