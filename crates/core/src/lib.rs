//! march-core: compose a Linux system for several CPU architectures and write
//! it to a bootable ISO, disk image or device.
//!
//! Layers: `adapter` (per-OS) → `layout` (boot config) → `target` (output).

pub mod arch;
pub mod event;
pub mod runner;

pub use arch::Arch;
