//! Generated protobuf wire types and file descriptor set for textproto parsing.

pub const DESCRIPTOR_SET: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/verifier_descriptor.bin"));

#[allow(clippy::all, clippy::pedantic, missing_docs)]
pub mod madgrades {
    pub mod verifier {
        pub mod v1 {
            include!(concat!(env!("OUT_DIR"), "/madgrades.verifier.v1.rs"));
        }
    }
}
