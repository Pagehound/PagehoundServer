//! Write only synthetic public text to a new EPUB.
#[path = "../fixtures/mod.rs"]
mod fixture;
use anyhow::{Context, Result};

fn main() -> Result<()> {
    let path = std::env::args_os()
        .nth(1)
        .context("expected a new .epub path")?;
    fixture::meadow(std::fs::File::create_new(path)?)
}
