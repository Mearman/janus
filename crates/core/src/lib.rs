//! janus-core: compose a Linux system for several CPU architectures and write
//! it to a bootable ISO, disk image or device.
//!
//! ```
//! use janus_core::{Arch, BuildSpec, Output};
//!
//! let mut spec = BuildSpec::new(
//!     "alpine",
//!     Output::Iso { path: "janus.iso".into() },
//!     "janus-work".into(),
//! );
//! spec.archs = vec![Arch::Amd64, Arch::Arm64];
//! spec.validate().unwrap();
//! ```
//!
//! [`build::build`] runs a validated spec; it needs a Linux host and root.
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
pub mod metadata;
pub mod persist;
pub mod protocol;
pub mod qemu;
pub mod runner;
pub mod shared;
pub mod spec;
pub mod target;

pub use arch::Arch;
pub use spec::{BuildSpec, Output, Persistence};
