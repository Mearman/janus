//! march-core: compose a Linux system for several CPU architectures and write
//! it to a bootable ISO, disk image or device.
//!
//! Layers: `adapter` (per-OS) → `layout` (boot config) → `target` (output).

pub mod adapter;
pub mod adapters;
pub mod arch;
pub mod build;
pub mod chroot;
pub mod device;
pub mod event;
pub mod host;
pub mod hybrid;
pub mod layout;
pub mod persist;
pub mod protocol;
pub mod qemu;
pub mod runner;
pub mod spec;
pub mod target;

pub use arch::Arch;
pub use spec::{BuildSpec, Output, Persistence};
