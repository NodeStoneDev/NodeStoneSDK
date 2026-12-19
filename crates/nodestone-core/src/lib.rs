//! Nodestone core: NCP protocol, HTTP, downloads, seeding and client state.
//!
//! The crate is split by concern, but the public names are kept close to the
//! 0.4 C++ API where that API was sound. The new invariants are stronger:
//! callbacks run on the caller's thread, cancellation is explicit, and no
//! callback is invoked after its operation returns.

pub mod cancel;
pub mod client;
pub mod config;
pub mod error;
pub mod http;
pub mod metadata;
pub mod protocol;
pub mod registry;
pub mod store;
pub mod types;
pub mod util;

pub use cancel::CancelHandle;
pub use client::Client;
pub use config::{
    Config, MetadataVerification, NetworkCost, Options, Provider, ProxyConfig, ProxyMode,
    SourceFilter, TlsConfig, UploadLimits, UploadPolicy,
};
pub use error::{Error, ErrorCode, ErrorPhase, Result};
pub use metadata::{VerifyOutcome, VerifyVerdict};
pub use types::{
    BatchItem, BatchOutcome, Delivery, DeliveryKind, Diagnostics, FileFailure, FileOutcome,
    FileRequest, LogEvent, Progress, ProgressScope, SeedFilePlan, SeedPlan, SeedState, SeedStatus,
    SeedVersionOptions, SeedVersionResult, TorrentFile, TorrentListing, TorrentMeta,
};

/// Version of the Rust core crate.
pub const SDK_VERSION: &str = env!("CARGO_PKG_VERSION");

/// NCP revision implemented by this core.
pub const NCP_VERSION: &str = "0.12.0";

/// SDK crate version (compatibility with the 0.4 wrapper).
pub fn sdk_version() -> &'static str {
    SDK_VERSION
}

/// NCP revision string (compatibility with the 0.4 wrapper).
pub fn ncp_version() -> &'static str {
    NCP_VERSION
}

/// Linked libtorrent version reported by the engine shim.
pub fn libtorrent_version() -> &'static str {
    nodestone_engine::libtorrent_version()
}
