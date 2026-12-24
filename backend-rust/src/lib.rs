//! Node Explorer Rust backend.
//!
//! One crate, five binaries: API, source ingest, liveness, exit probe and
//! IP attributes. The Go services and the PHP API are replaced module by
//! module; PostgreSQL schema, JSON contracts and the Xray/Mihomo kernels
//! stay unchanged.

#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

pub mod api;
pub mod attributes;
pub mod collector;
pub mod config;
pub mod domain;
pub mod exitprobe;
pub mod ingestion;
pub mod ipcheck;
pub mod kernel;
pub mod liveness;
pub mod runtime;
pub mod store;
