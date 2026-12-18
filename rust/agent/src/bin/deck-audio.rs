use anyhow::Result;
use std::io::Read;
fn main() -> Result<()> {
    let mut raw = Vec::new();
    std::io::stdin().take(1024).read_to_end(&mut raw)?;
    let command = deck_core::parse(&raw)?;
    println!("{}", deck_agent::platform::sensor(&command)?);
    Ok(())
}
