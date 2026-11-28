//! Concrete Linux kernel and OS adapter implementations.
//!
//! All `unsafe` syscall boundaries live in this layer with explicit `// SAFETY:` comments.

pub mod builder;
pub mod cgroup;
pub mod dns;
pub mod id;
pub mod image_store;
pub mod metrics;
pub mod net_store;
pub mod network;
pub mod nftables;
pub mod oci;
pub mod overlay;
pub mod rootfs;
pub mod runtime;
pub mod security;
pub mod store;
pub mod volume_store;
