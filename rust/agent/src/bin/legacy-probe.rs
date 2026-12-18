#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    anyhow::ensure!(args.len() == 1, "one isolated mode required");
    match args[0].as_str() {
        "--classic-fixture" => deck_agent::legacy::serve(false).await,
        "--loopback-test" => deck_agent::legacy::serve(true).await,
        _ => anyhow::bail!("requires --loopback-test or --classic-fixture"),
    }
}
