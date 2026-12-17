//! Concrete OS adapters.

pub mod alpine;
pub mod arch;
pub mod bazzite;
pub mod common;
pub mod debian;
pub mod fedora;
pub mod oci;

use crate::adapter::OsAdapter;
use anyhow::{bail, Result};

pub fn ids() -> &'static [&'static str] {
    &["ubuntu", "debian", "alpine", "fedora", "arch", "bazzite"]
}

pub fn get(id: &str) -> Result<Box<dyn OsAdapter>> {
    match id {
        "ubuntu" => Ok(Box::new(debian::DebianFamily::ubuntu())),
        "debian" => Ok(Box::new(debian::DebianFamily::debian())),
        "alpine" => Ok(Box::new(alpine::Alpine)),
        "fedora" => Ok(Box::new(fedora::RpmFamily::fedora())),
        "arch" => Ok(Box::new(arch::ArchLinux)),
        "bazzite" => Ok(Box::new(bazzite::Bazzite)),
        other => bail!("unknown distro '{other}' (available: {})", ids().join(", ")),
    }
}
