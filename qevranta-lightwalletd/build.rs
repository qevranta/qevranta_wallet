// qevranta-lightwalletd/build.rs
// Generates tonic/prost types from the vendored lightwallet-protocol protos.
//
// protoc is taken from protoc-bin-vendored so contributors do not need it on
// PATH. If that binary is unavailable, an existing PROTOC (or a system protoc)
// is used instead.

use std::path::PathBuf;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    if std::env::var_os("PROTOC").is_none() {
        if let Ok(p) = protoc_bin_vendored::protoc_bin_path() {
            std::env::set_var("PROTOC", p);
        }
    }

    let protos = [proto("service.proto"), proto("compact_formats.proto")];

    tonic_build::configure()
        .build_server(false) // client only
        .build_client(true)
        .compile_protos(&protos, &[proto_dir()])?;

    for p in protos {
        println!("cargo:rerun-if-changed={}", p.display());
    }
    Ok(())
}

fn proto_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("proto")
}

fn proto(name: &str) -> PathBuf {
    proto_dir().join(name)
}
