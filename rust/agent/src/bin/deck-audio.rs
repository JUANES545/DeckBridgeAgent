use anyhow::{Result, ensure};
fn main() -> Result<()> {
    let level = std::env::args()
        .nth(1)
        .map(|v| v.parse::<u8>())
        .transpose()?;
    ensure!(level.is_none_or(|v| v <= 100), "volume range");
    println!("{}", deck_agent::platform::native_audio(level)?);
    Ok(())
}
