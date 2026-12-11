//! Concrete OS adapters.

pub mod debian;

use crate::adapter::OsAdapter;
use anyhow::{bail, Result};

pub fn ids() -> &'static [&'static str] {
    &["ubuntu", "debian"]
}

pub fn get(id: &str) -> Result<Box<dyn OsAdapter>> {
    match id {
        "ubuntu" => Ok(Box::new(debian::DebianFamily::ubuntu())),
        "debian" => Ok(Box::new(debian::DebianFamily::debian())),
        other => bail!("unknown distro '{other}' (available: {})", ids().join(", ")),
    }
}
