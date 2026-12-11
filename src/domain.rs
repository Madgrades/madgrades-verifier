//! Pure verification domain: validated types, declarative config parsing,
//! release gates, stratified sampling, statistical confidence intervals,
//! end-to-end chain parity, and report rendering. Zero I/O lives here.

pub mod config;
pub mod gates;
pub mod parity;
pub mod report;
pub mod sampler;
pub mod stats;
pub mod types;
