//! Concrete Linux kernel and OS adapter implementations.
//!
//! All `unsafe` syscall boundaries live in this layer with explicit `// SAFETY:` comments.

pub mod id;
pub mod image_store;
pub mod overlay;
pub mod rootfs;
pub mod runtime;
pub mod store;
