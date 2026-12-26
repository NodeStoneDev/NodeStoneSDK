//! Nodestone core: NCP protocol, HTTP, downloads, seeding and client state.
//!
//! The crate is split by concern. Callbacks run on the caller's thread,
//! cancellation is explicit, and no callback is invoked after its operation
//! returns.

pub mod async_api;
pub mod cancel;
pub mod client;
pub mod config;
mod content_encoding;
pub mod error;
pub mod http;
pub mod metadata;
pub mod protocol;
pub mod registry;
pub mod store;
pub mod types;
pub mod util;

pub use async_api::{open_async, spawn_blocking, AsyncTask};
pub use cancel::CancelHandle;
pub use client::{Client, DiagnosticSink};
pub use config::{
    Config, MetadataVerification, NatTraversal, NetworkCost, Options, Provider, ProxyConfig,
    ProxyMode, SourceFilter, TlsConfig, UploadLimits, UploadPolicy,
};
pub use error::{Error, ErrorCode, ErrorPhase, Result};
pub use metadata::{VerifyOutcome, VerifyVerdict};
pub use types::{
    BatchItem, BatchOutcome, Delivery, DeliveryKind, DiagnosticEvent, Diagnostics, FileFailure,
    FileOutcome, FileRequest, LogEvent, Progress, ProgressScope, SeedFilePlan, SeedPlan, SeedState,
    SeedStatus, SeedVersionOptions, SeedVersionResult, TorrentFile, TorrentListing, TorrentMeta,
};

/// Version of the Rust core crate.
pub const SDK_VERSION: &str = env!("CARGO_PKG_VERSION");

/// NCP revision implemented by this core.
pub const NCP_VERSION: &str = "v0.12";

/// SDK crate version.
pub fn sdk_version() -> &'static str {
    SDK_VERSION
}

/// NCP revision string.
pub fn ncp_version() -> &'static str {
    NCP_VERSION
}

/// Linked libtorrent version reported by the engine shim.
pub fn libtorrent_version() -> &'static str {
    nodestone_engine::libtorrent_version()
}
