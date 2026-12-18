use anyhow::Result;
use deck_agent::{
    state::{Owner, State},
    studio::{Listener, echo},
};
use serde_json::json;

#[test]
fn durable_receipts_and_lock() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let open = || State::open(Owner::acquire(dir.path())?, "test".into());
    let db = open()?;
    assert!(open().is_err());
    let action = json!({"type":"test_echo"});
    let id = uuid::Uuid::new_v4().to_string();
    assert_eq!(db.perform("phone", &id, &action, echo)?.0, 200);
    drop(db);
    let db = open()?;
    assert_eq!(
        db.perform("phone", &id, &action, |_| panic!("duplicate"))?
            .0,
        200
    );
    assert_eq!(db.perform("phone", &id, &json!({}), echo)?.0, 409);
    assert_eq!(db.perform("mcp", &id, &json!({}), echo)?.0, 403);
    Ok(())
}

#[tokio::test]
async fn cannot_bind_does_not_persist_and_wrong_san_fails() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let socket = std::net::TcpListener::bind("127.0.0.1:0")?;
    let addr = socket.local_addr()?.to_string().parse()?;
    assert!(Listener::bind(addr, dir.path()).await.is_err());
    assert!(!dir.path().join("identity.pem").exists());
    drop(socket);
    let listener = Listener::bind(addr, dir.path()).await?;
    let pin = listener.state.lock().unwrap().host_id.clone();
    drop(listener);
    assert!(
        Listener::bind("127.0.0.2:0".parse()?, dir.path())
            .await
            .is_err()
    );
    assert_eq!(
        Listener::bind(addr, dir.path())
            .await?
            .state
            .lock()
            .unwrap()
            .host_id,
        pin
    );
    Ok(())
}
