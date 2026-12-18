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
fn request(
    state: &mut State,
    method: Method,
    path: &str,
    headers: HeaderMap,
    body: Bytes,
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
    if route != "pair" && (auth.next().is_some() || !state.authenticate(value)?) {
        return Ok(response(error(401, "unauthorized")));
    }
    let mut policy = crate::platform::catalog(&state.owner.folder)?;
    if state.media {
        policy["media"] = true.into();
    }
    if state.shortcuts {
        policy["shortcuts"] = true.into();
    }
    if state.audio {
        policy["audio"] = true.into();
        policy["mixer"] = true.into();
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
        let mut snapshot = crate::platform::status(&policy);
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
        let mut state = state
            .lock()
            .map_err(|_| anyhow::anyhow!("state unavailable"))?;
        request(&mut state, method, uri.path(), headers, body)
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
