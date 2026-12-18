use crate::state::{Owner, Reply, State, error};
use anyhow::{Context, Result, ensure};
use axum::{
    Router,
    body::Bytes,
    extract::{DefaultBodyLimit, State as Shared},
    http::{HeaderMap, Method, StatusCode, Uri, header},
    response::{IntoResponse, Response},
    routing::any,
};
use axum_server::tls_rustls::{RustlsConfig, from_tcp_rustls};
use deck_core::{LIMIT, digest, parse};
use serde_json::{Value, json};
use std::{
    io::Write,
    net::{SocketAddr, SocketAddrV4, TcpListener},
    path::Path,
    sync::{Arc, Mutex},
};
use time::{Duration, OffsetDateTime};
use x509_parser::prelude::{FromDer, GeneralName, X509Certificate};

pub type Store = Arc<Mutex<State>>;
pub type Shutdown = axum_server::Handle<SocketAddr>;
pub const VERSION: &str = concat!(env!("CARGO_PKG_VERSION"), "-rust-preview");

pub fn check_identity(folder: &Path) -> Result<()> {
    let owner = Owner::acquire(folder)?;
    let (pin, _) = certificate(folder, "127.0.0.1:8768".parse()?)?;
    ensure!(!State::open(owner, pin)?.paired()?, "unexpected pairing");
    Ok(())
}

fn certificate(folder: &Path, address: SocketAddrV4) -> Result<(String, Vec<u8>)> {
    let path = folder.join("identity.pem");
    ensure!(!path.is_symlink(), "invalid identity");
    if !path.exists() {
        ensure!(
            !folder.join("studio.sqlite3").exists(),
            "missing identity for existing state"
        );
        let mut params = rcgen::CertificateParams::new(vec![address.ip().to_string()])?;
        params.not_before = OffsetDateTime::now_utc() - Duration::minutes(5);
        params.not_after = OffsetDateTime::now_utc() + Duration::days(3650);
        let key = rcgen::KeyPair::generate()?;
        let cert = params.self_signed(&key)?;
        let mut tmp = tempfile::NamedTempFile::new_in(folder)?;
        tmp.write_all(cert.pem().as_bytes())?;
        tmp.write_all(key.serialize_pem().as_bytes())?;
        tmp.as_file().sync_all()?;
        tmp.persist_noclobber(&path)?;
    }
    let pem = deck_core::read(&path)?;
    let certs = rustls_pemfile::certs(&mut pem.as_slice()).collect::<std::io::Result<Vec<_>>>()?;
    ensure!(certs.len() == 1, "one leaf certificate required");
    let der = &certs[0];
    let (_, cert) =
        X509Certificate::from_der(der).map_err(|_| anyhow::anyhow!("invalid certificate"))?;
    let san = cert.subject_alternative_name()?.context("missing SAN")?;
    let names = &san.value.general_names;
    ensure!(
        cert.validity().is_valid()
            && names
                .iter()
                .any(|n| matches!(n,GeneralName::IPAddress(ip) if *ip==address.ip().octets())),
        "invalid certificate date or IP"
    );
    Ok((digest(der), pem))
}

pub struct Listener {
    pub state: Store,
    pub addr: SocketAddr,
    pub shutdown: Shutdown,
    socket: TcpListener,
    tls: RustlsConfig,
}
impl Listener {
    pub async fn bind(addr: SocketAddrV4, folder: &Path) -> Result<Self> {
        let ip = addr.ip();
        ensure!(
            ip.is_loopback()
                || ip.is_private()
                || (ip.octets()[0] == 100 && (64..=127).contains(&ip.octets()[1])),
            "private IPv4 required"
        );
        let socket = TcpListener::bind(addr)?;
        socket.set_nonblocking(true)?;
        let owner = Owner::acquire(folder)?;
        let (pin, pem) = certificate(folder, addr)?;
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        let tls = RustlsConfig::from_pem(pem.clone(), pem).await?;
        let state = Arc::new(Mutex::new(State::open(owner, pin)?));
        Ok(Self {
            state,
            addr: socket.local_addr()?,
            shutdown: Shutdown::new(),
            socket,
            tls,
        })
    }
    pub async fn serve(self) -> Result<()> {
        let app = Router::new()
            .fallback(any(handle))
            .layer(DefaultBodyLimit::max(LIMIT + 1024))
            .with_state(self.state);
        from_tcp_rustls(self.socket, self.tls)?
            .handle(self.shutdown)
            .serve(app.into_make_service())
            .await?;
        Ok(())
    }
}

fn response((code, value): Reply) -> Response {
    (
        StatusCode::from_u16(code).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
        axum::Json(value),
    )
        .into_response()
}
fn phone_policy(state: &State) -> Result<Value> {
    let mut policy = crate::platform::catalog(&state.owner.folder)?;
    policy["media"] = state.media.into();
    policy["shortcuts"] = state.shortcuts.into();
    policy["audio"] = state.audio.into();
    policy["mixer"] = state.audio.into();
    Ok(policy)
}
fn request(
    store: &Store,
    method: Method,
    path: &str,
    headers: HeaderMap,
    body: Bytes,
    read_status: impl FnOnce(&Value) -> Value,
) -> Result<Response> {
    let Some(route) = path.strip_prefix("/studio/v1/") else {
        return Ok(response(error(404, "not_found")));
    };
    if method != Method::GET && method != Method::POST {
        return Ok(response(error(405, "method_not_allowed")));
    }
    let get = method == Method::GET;
    if get && !matches!(route, "config" | "status")
        || !get && !matches!(route, "action" | "pair" | "config")
    {
        return Ok(response(error(404, "not_found")));
    }
    if headers.contains_key(header::TRANSFER_ENCODING)
        || get && !body.is_empty()
        || !get
            && (body.is_empty()
                || body.len()
                    > if route == "config" {
                        LIMIT + 1024
                    } else {
                        32768
                    }
                || headers.get_all(header::CONTENT_LENGTH).iter().count() != 1)
    {
        return Ok(response(error(400, "invalid_body")));
    }
    let mut auth = headers.get_all(header::AUTHORIZATION).iter();
    let value = auth
        .next()
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    let lock = || {
        store
            .lock()
            .map_err(|_| anyhow::anyhow!("state unavailable"))
    };
    let mut state = lock()?;
    if route != "pair" && (auth.next().is_some() || !state.authenticate(value)?) {
        return Ok(response(error(401, "unauthorized")));
    }
    if get {
        if route == "config" {
            return Ok(match &state.shared {
                Some(bytes) => (
                    [
                        (
                            header::CONTENT_TYPE,
                            "application/json; charset=utf-8".to_owned(),
                        ),
                        (header::ETAG, format!("\"{}\"", digest(bytes))),
                    ],
                    bytes.clone(),
                )
                    .into_response(),
                None => StatusCode::NO_CONTENT.into_response(),
            });
        }
        let policy = phone_policy(&state)?;
        let sensors = state.sensors.clone();
        let Ok(_reading) = sensors.try_lock() else {
            return Ok(response(error(503, "status_busy")));
        };
        drop(state);
        let mut snapshot = read_status(&policy);
        let mut state = lock()?;
        if !state.authenticate(value)? {
            return Ok(response(error(401, "unauthorized")));
        }
        if phone_policy(&state)? != policy {
            return Ok(response(error(409, "permissions_changed")));
        }
        snapshot["capabilities"]
            .as_array_mut()
            .unwrap()
            .push("profile_sync".into());
        snapshot["ok"] = true.into();
        snapshot["host_id"] = state.host_id.clone().into();
        snapshot["protocol"] = 1.into();
        snapshot["agent_version"] = VERSION.into();
        snapshot["config_revision"] = json!(state.revision());
        snapshot["config_proposal"] = json!(state.proposal);
        return Ok(response((200, snapshot)));
    }
    let data = match parse(&body) {
        Ok(v) if v.is_object() => v,
        _ => return Ok(response(error(400, "invalid_body"))),
    };
    Ok(response(match route {
        "pair" => state.pair(&data)?,
        "config" => state.propose(&data),
        _ => {
            let policy = phone_policy(&state)?;
            let result = state.perform(
                "phone",
                data["id"].as_str().unwrap_or_default(),
                &data["action"],
                |action| crate::platform::dispatch(&policy, action),
            )?;
            state.last_result = Some((result.0, std::time::Instant::now()));
            result
        }
    }))
}
pub fn echo(action: &Value) -> Result<(), (u16, &'static str)> {
    if *action == json!({"type":"test_echo"}) {
        Ok(())
    } else {
        Err((403, "not_allowed"))
    }
}
async fn handle(
    Shared(state): Shared<Store>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let result = tokio::task::spawn_blocking(move || {
        request(
            &state,
            method,
            uri.path(),
            headers,
            body,
            crate::platform::status,
        )
    })
    .await;
    let mut out = match result {
        Ok(Ok(r)) => r,
        _ => response(error(500, "execution_failed")),
    };
    out.headers_mut().insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-store"),
    );
    out
}

#[test]
fn slow_sensors_do_not_block_dispatch_or_return_revoked_data() -> Result<()> {
    use std::sync::mpsc::channel;
    let dir = tempfile::tempdir()?;
    let mut db = State::open(Owner::acquire(dir.path())?, "fixture".into())?;
    let invite = db.invite("127.0.0.1:8768".parse()?)?;
    let (_,paired)=db.pair(&json!({"invite":invite.split_once("&invite=").unwrap().1,"mobile_device_id":"test","mobile_display_name":"test"}))?;
    let mut headers = HeaderMap::new();
    headers.insert(
        header::AUTHORIZATION,
        format!("Bearer {}", paired["token"].as_str().unwrap()).parse()?,
    );
    let store = Arc::new(Mutex::new(db));
    for status in [409, 401] {
        let (started, ready) = channel();
        let (release, wait) = channel();
        let db = store.clone();
        let auth = headers.clone();
        let task = std::thread::spawn(move || {
            request(
                &db,
                Method::GET,
                "/studio/v1/status",
                auth,
                Bytes::new(),
                |_| {
                    started.send(()).unwrap();
                    wait.recv_timeout(std::time::Duration::from_secs(5))
                        .unwrap();
                    json!({"capabilities":[]})
                },
            )
        });
        ready.recv_timeout(std::time::Duration::from_secs(5))?;
        assert!(store.try_lock().is_ok());
        let body = Bytes::from(
            json!({"id":uuid::Uuid::new_v4().to_string(),"action":{"type":"test_echo"}})
                .to_string(),
        );
        let mut auth = headers.clone();
        auth.insert(header::CONTENT_LENGTH, body.len().into());
        assert_eq!(
            request(
                &store,
                Method::POST,
                "/studio/v1/action",
                auth,
                body,
                |_| unreachable!()
            )?
            .status(),
            200
        );
        if status == 409 {
            store.lock().unwrap().audio = true;
        } else {
            store.lock().unwrap().forget()?;
        }
        release.send(())?;
        assert_eq!(task.join().unwrap()?.status(), status);
    }
    Ok(())
}

#[tokio::test]
async fn failed_bind_preserves_state_and_wrong_san_is_rejected() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let occupied = TcpListener::bind("127.0.0.1:0")?;
    let addr = SocketAddrV4::new(std::net::Ipv4Addr::LOCALHOST, occupied.local_addr()?.port());
    assert!(Listener::bind(addr, dir.path()).await.is_err());
    assert!(dir.path().read_dir()?.next().is_none());
    let original = certificate(dir.path(), addr)?;
    assert!(certificate(dir.path(), "127.0.0.2:0".parse()?).is_err());
    assert_eq!(certificate(dir.path(), addr)?.0, original.0);
    Ok(())
}

#[test]
fn expired_certificate_is_not_replaced() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut params = rcgen::CertificateParams::new(vec!["127.0.0.1".into()])?;
    params.not_before = OffsetDateTime::now_utc() - Duration::days(2);
    params.not_after = OffsetDateTime::now_utc() - Duration::days(1);
    let pem = params.self_signed(&rcgen::KeyPair::generate()?)?.pem();
    let path = dir.path().join("identity.pem");
    std::fs::write(&path, &pem)?;
    assert!(certificate(dir.path(), "127.0.0.1:0".parse()?).is_err());
    assert_eq!(std::fs::read_to_string(path)?, pem);
    Ok(())
}
