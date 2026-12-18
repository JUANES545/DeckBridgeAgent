use anyhow::Result;
use deck_core::{LIMIT, decode, encode};
use std::io::{Read, Write};

fn main() -> Result<()> {
    let mut raw = Vec::new();
    std::io::stdin()
        .take((LIMIT + 1) as u64)
        .read_to_end(&mut raw)?;
    std::io::stdout().write_all(&encode(&decode(&raw)?)?)?;
    Ok(())
}
