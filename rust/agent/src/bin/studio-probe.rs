use anyhow::{Context, Result, ensure};
use deck_agent::studio::Listener;
use std::{
    io::{BufRead, Write},
    path::PathBuf,
};

#[tokio::main]
async fn main() -> Result<()> {
    let folder = PathBuf::from(
        std::env::args_os()
            .nth(1)
            .context("private empty test directory required")?,
    );
    let host = Listener::bind("127.0.0.1:0".parse()?, &folder).await?;
    let addr = host.addr;
    let state = host.state.clone();
    let stop = host.shutdown.clone();
    let server = tokio::spawn(host.serve());
    tokio::task::spawn_blocking(move || -> Result<()> {
        println!("{} {}", addr.port(), state.lock().unwrap().host_id);
        std::io::stdout().flush()?;
        for line in std::io::stdin().lock().lines() {
            let line = line?;
            let mut db = state.lock().unwrap();
            match line.as_str() {
                "invite" => {
                    let path = folder.join("invite.uri");
                    let mut file = tempfile::NamedTempFile::new_in(&folder)?;
                    file.write_all(db.invite(addr)?.as_bytes())?;
                    file.persist_noclobber(path)?;
                }
                "revoke" => db.forget()?,
                "cancel" => db.cancel(),
                "quit" => break,
                _ => {
                    let (verb, revision) =
                        line.split_once(' ').context("expected review decision")?;
                    ensure!(matches!(verb, "accept" | "reject"), "unknown command");
                    db.review(revision, verb == "accept")?;
                }
            }
            println!("ok");
            std::io::stdout().flush()?;
        }
        Ok(())
    })
    .await??;
    stop.shutdown();
    server.await??;
    Ok(())
}
