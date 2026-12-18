#[tokio::main]
async fn main() -> anyhow::Result<()> {
    anyhow::ensure!(
        std::env::args().nth(1).as_deref() == Some("--loopback-test"),
        "requires --loopback-test"
    );
    deck_agent::legacy::serve().await
}
