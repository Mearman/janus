//! Concrete OS adapters.

use crate::adapter::OsAdapter;
use anyhow::{bail, Result};

pub fn ids() -> &'static [&'static str] {
    &[]
}

pub fn get(id: &str) -> Result<Box<dyn OsAdapter>> {
    bail!("unknown distro '{id}'")
}
