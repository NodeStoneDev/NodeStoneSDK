//! Safe, ergonomic Rust API over the Nodestone Client SDK.
//!
//! The SDK (a C++ library exposed through a C ABI) provides the verified manifest,
//! torrent resolution, aggregated web-seed downloading, and BitTorrent v2 seeding.
//! This crate wraps it in owned Rust types and adds the client-level logic a
//! NodeStone seeder needs:
//!
//! * [`Client`] — a thin, memory-safe handle over one SDK client.
//! * [`config`] — [`Config`]/[`Provider`]/[`Options`] to build one.
//! * [`types`] — owned result types ([`TorrentMeta`], [`SeedStatus`], ...).
//! * [`error`] — one [`Error`] type for every failure mode.
//!
//! ## Example
//!
//! ```no_run
//! use nodestone_core::{Client, Config};
//!
//! # fn main() -> nodestone_core::Result<()> {
//! let mut client = Client::open(Config::minecraft("./cache", "./downloads"))?;
//! client.refresh_manifest()?;
//! for listing in client.list_torrents()? {
//!     println!("{} {}", listing.torrenthash, listing.name);
//! }
//! # Ok(())
//! # }
//! ```

pub mod client;
pub mod config;
pub mod error;
pub mod types;

pub use client::Client;
pub use config::{Config, Options, Provider, SourceFilter, UploadLimits};
pub use error::{Error, Result};
pub use types::{
    BatchOutcome, Delivery, DeliveryKind, FileFailure, FileOutcome, FileRequest, Progress,
    SeedState, SeedStatus, TorrentFile, TorrentListing, TorrentMeta,
};

/// The version reported by the linked SDK, e.g. `"0.11.0"`.
pub fn sdk_version() -> String {
    unsafe { nodestone_sys::cstr_to_string(nodestone_sys::nodestone_sdk_version()) }
}

/// The NCP protocol version the linked SDK speaks, e.g. `"0.10"`.
pub fn ncp_version() -> String {
    unsafe { nodestone_sys::cstr_to_string(nodestone_sys::nodestone_ncp_version()) }
}

/// The libtorrent version the linked SDK is built against.
pub fn libtorrent_version() -> String {
    unsafe { nodestone_sys::cstr_to_string(nodestone_sys::nodestone_libtorrent_version()) }
}
