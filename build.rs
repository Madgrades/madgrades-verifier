use std::{env, io, path::PathBuf};

fn main() -> io::Result<()> {
    let out_dir = PathBuf::from(env::var("OUT_DIR").map_err(io::Error::other)?);
    let descriptor_path = out_dir.join("verifier_descriptor.bin");
    println!("cargo:rerun-if-changed=proto/madgrades/verifier/v1/config.proto");
    prost_build::Config::new()
        .file_descriptor_set_path(&descriptor_path)
        .compile_protos(&["proto/madgrades/verifier/v1/config.proto"], &["proto"])
}
