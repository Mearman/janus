//! Concrete OS adapters.

pub mod alpine;
pub mod common;
pub mod debian;
pub mod fedora;
pub mod oci;

use crate::adapter::OsAdapter;
use anyhow::{bail, Result};

pub fn ids() -> &'static [&'static str] {
    &["ubuntu", "debian", "alpine", "fedora"]
}

pub fn get(id: &str) -> Result<Box<dyn OsAdapter>> {
    match id {
        "ubuntu" => Ok(Box::new(debian::DebianFamily::ubuntu())),
        "debian" => Ok(Box::new(debian::DebianFamily::debian())),
        "alpine" => Ok(Box::new(alpine::Alpine)),
        "fedora" => Ok(Box::new(fedora::RpmFamily::fedora())),
        other => bail!("unknown distro '{other}' (available: {})", ids().join(", ")),
    }
}
