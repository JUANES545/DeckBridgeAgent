//! Legacy contract preview: local test endpoints only. Approval belongs to the console.
use anyhow::{Context, Result, ensure};
use axum::{
    Router,
    body::Bytes,
    extract::{DefaultBodyLimit, State},
    http::{HeaderMap, Method, StatusCode, Uri},
    response::{IntoResponse, Response},
    routing::any,
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    net::{Ipv4Addr, SocketAddr},
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use subtle::ConstantTimeEq;
use tokio::net::UdpSocket;

const QR: &str = "__deckbridge_qr_invite__";
const MAGIC: &[u8] = b"DECKBRIDGE_DISCOVER_v1";
const PENDING: &str = "pending_approval";
fn os() -> &'static str {
    if cfg!(windows) { "windows" } else { "darwin" }
}
fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}
struct Session {
    body: Value,
    display: String,
    expires: Instant,
}
#[derive(Default)]
pub struct Legacy {
    sessions: HashMap<String, Session>,
    token: Option<String>,
    paired: Option<Value>,
    state: Option<crate::state::Owner>,
    pub media: bool,
    pub shortcuts: bool,
    pub audio: bool,
}
impl Legacy {
    pub fn open(owner: crate::state::Owner) -> Result<Self> {
        let file = owner.folder.join("paired_device.json");
        ensure!(!file.is_symlink(), "invalid pairing path");
        let mut db = Self::default();
        if file.try_exists()? {
            let mut record = deck_core::parse(&deck_core::read(&file)?)?;
            let token = record
                .as_object_mut()
                .context("device record")?
                .remove("pair_token")
                .context("token")?;
            let secret = token
                .as_str()
                .filter(|s| !s.is_empty())
                .context("pair token")?;
            ensure!(
                record["mobile_device_id"].is_string() && record["paired_at_ms"].is_u64(),
                "device record"
            );
            db.token = Some(secret.into());
            db.paired = Some(record);
        }
        db.state = Some(owner);
        Ok(db)
    }
    pub fn unpair(&mut self) -> Result<()> {
        if let Some(owner) = &self.state {
            let file = owner.folder.join("paired_device.json");
            if file.try_exists()? {
                std::fs::remove_file(file)?;
            }
        }
        *self = Self {
            state: self.state.take(),
            ..Self::default()
        };
        Ok(())
    }
    pub fn paired(&self) -> bool {
        self.token.is_some()
    }
    pub fn pending(&mut self) -> Option<(String, String)> {
        self.purge();
        self.sessions
            .values()
            .filter(|s| s.body["status"] == PENDING && s.body["mobile_device_id"] != QR)
            .max_by_key(|s| s.expires)
            .map(|s| {
                (
                    s.display.clone(),
                    s.body["pairing_code"].as_str().unwrap().into(),
                )
            })
    }
    pub fn qr(&mut self) -> Result<String> {
        let session = self.create(QR)?;
        Ok(format!(
            "deckbridge://pair?h=127.0.0.1&p=8765&v=1&sid={}",
            session["session_id"].as_str().unwrap()
        ))
    }
    pub fn has_qr(&self) -> bool {
        self.sessions
            .values()
            .any(|s| s.body["mobile_device_id"] == QR && s.body["status"] == PENDING)
    }
    pub fn cancel_qr(&mut self) {
        self.sessions
            .retain(|_, s| s.body["mobile_device_id"] != QR);
    }
    fn purge(&mut self) {
        let instant = Instant::now();
        self.sessions.retain(|_, s| {
            if s.expires <= instant && s.body["status"] == PENDING {
                s.body["status"] = "expired".into();
            }
            instant < s.expires + Duration::from_secs(120)
        });
    }
    pub fn create(&mut self, device: &str) -> Result<Value> {
        self.purge();
        ensure!(
            !device.trim().is_empty() && self.sessions.len() < 128,
            "invalid session"
        );
        for session in self.sessions.values_mut() {
            if session.body["status"] == PENDING
                && (session.body["mobile_device_id"] == device
                    || session.body["mobile_device_id"] == QR)
            {
                session.body["status"] = "superseded".into();
            }
        }
        let id = format!("ps_{}", uuid::Uuid::new_v4().simple());
        let chars = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
        let code: String = (0..6)
            .map(|_| chars[rand::random_range(0..chars.len())] as char)
            .collect();
        let start = now();
        let body = json!({"ok":true,"session_id":id,"pairing_code":code,"mobile_device_id":device,"created_at_ms":start,
                         "expires_at_ms":start+900000,"status":PENDING});
        self.sessions.insert(
            id,
            Session {
                body: body.clone(),
                display: "Android".into(),
                expires: Instant::now() + Duration::from_secs(900),
            },
        );
        Ok(body)
    }
    pub fn respond(&mut self, code: &str, approve: bool) -> Result<()> {
        self.purge();
        let pending: Vec<_> = self
            .sessions
            .iter()
            .filter(|(_, s)| {
                s.body["status"] == PENDING
                    && s.body["pairing_code"] == code
                    && s.body["mobile_device_id"] != QR
            })
            .map(|(k, _)| k.clone())
            .collect();
        ensure!(pending.len() == 1, "no unique pending request");
        let s = self.sessions.get_mut(&pending[0]).unwrap();
        if !approve {
            s.body["status"] = "rejected".into();
            return Ok(());
        }
        let token = format!("pt_{}", URL_SAFE_NO_PAD.encode(rand::random::<[u8; 32]>()));
        let mut record = json!({"mobile_device_id":s.body["mobile_device_id"],"mobile_display_name":s.display,"paired_at_ms":now()});
        if let Some(owner) = &self.state {
            use std::io::Write;
            let mut tmp = tempfile::NamedTempFile::new_in(&owner.folder)?;
            record["pair_token"] = token.clone().into();
            tmp.write_all(&serde_json::to_vec(&record)?)?;
            tmp.as_file().sync_all()?;
            tmp.persist(owner.folder.join("paired_device.json"))?;
            record.as_object_mut().unwrap().remove("pair_token");
        }
        self.paired = Some(record);
        self.media = false;
        self.audio = false;
        self.shortcuts = false;
        s.body["pair_token"] = token.clone().into();
        s.body["status"] = "consumed".into();
        self.token = Some(token);
        for other in self.sessions.values_mut() {
            if other.body["status"] == PENDING {
                other.body["status"] = "superseded".into();
            }
        }
        Ok(())
    }
    fn route(
        &mut self,
        path: &str,
        method: Method,
        headers: &HeaderMap,
        data: &Value,
    ) -> (u16, Value) {
        self.purge();
        let paired = self.token.is_some();
        let pending = self.sessions.values().any(|s| s.body["status"] == PENDING);
        let label = match (paired, pending) {
            (true, true) => "paired_with_pending",
            (true, false) => "paired",
            (false, true) => "waiting_for_confirmation",
            _ => "idle",
        };
        let token = headers
            .get("X-DeckBridge-Pair-Token")
            .and_then(|h| h.to_str().ok());
        let valid = token
            .zip(self.token.as_ref())
            .is_some_and(|(a, b)| bool::from(a.as_bytes().ct_eq(b.as_bytes())));
        let err = crate::state::error;
        if method == Method::GET {
            if path == "/v1/pairing/host/status" {
                return (
                    200,
                    json!({"ok":true,"agent_pairing_state":label,"paired_device":self.paired}),
                );
            }
            if path == "/health" {
                let mut p = json!({"agent_state":label,"paired":paired,"action_requires_pair_token":paired});
                if token.is_some() {
                    p["pair_token_valid"] = valid.into();
                }
                return (
                    200,
                    json!({"ok":true,"agent_os":os(),"pairing":p,"lan_discovery":{"listening":true}}),
                );
            }
            if path == "/api/status" {
                return (
                    200,
                    json!({"state":label,"lan_ip":"127.0.0.1","port":8765,"udp_ok":true,"last_actions":[],"version":crate::studio::VERSION}),
                );
            }
            if let Some(id) = path.strip_prefix("/v1/pairing/sessions/") {
                return self
                    .sessions
                    .get(id)
                    .map_or_else(|| err(404, "session_not_found"), |s| (200, s.body.clone()));
            }
        }
        if method == Method::POST {
            let device = data["mobile_device_id"].as_str().unwrap_or("").trim();
            let display: String = data["mobile_display_name"]
                .as_str()
                .unwrap_or("Android")
                .chars()
                .filter(|c| !c.is_control())
                .take(120)
                .collect();
            if let Some(id) = path
                .strip_prefix("/v1/pairing/host/qr-sessions/")
                .and_then(|v| v.strip_suffix("/cancel"))
            {
                let Some(s) = self.sessions.get_mut(id) else {
                    return err(404, "session_not_found");
                };
                if s.body["mobile_device_id"] != QR || s.body["status"] != PENDING {
                    return err(400, "not_pending");
                }
                s.body["status"] = "cancelled".into();
                return (200, json!({"ok":true}));
            }
            if path == "/v1/pairing/sessions" || path == "/v1/pairing/host/qr-sessions" {
                if device == QR {
                    return err(400, "invalid_device");
                }
                return match self.create(if path.ends_with("qr-sessions") {
                    QR
                } else {
                    device
                }) {
                    Ok(v) => {
                        let id = v["session_id"].as_str().unwrap();
                        self.sessions.get_mut(id).unwrap().display = display;
                        (200, v)
                    }
                    Err(_) => err(400, "invalid_session"),
                };
            }
            if let Some((id, op)) = path
                .strip_prefix("/v1/pairing/sessions/")
                .and_then(|s| s.split_once('/'))
            {
                let Some(s) = self.sessions.get_mut(id) else {
                    return err(404, "session_not_found");
                };
                if s.body["status"] != PENDING || device.is_empty() || device == QR {
                    return err(400, "invalid_session");
                }
                if op == "claim" && s.body["mobile_device_id"] == QR {
                    s.body["mobile_device_id"] = device.into();
                    s.display = display;
                }
                if s.body["mobile_device_id"] != device {
                    return err(409, "device_mismatch");
                }
                if op == "cancel" {
                    s.body["status"] = "cancelled".into();
                } else if op != "claim" {
                    return err(404, "not_found");
                }
                return (200, json!({"ok":true,"session_id":id}));
            }
            if path == "/action" {
                if !valid {
                    return err(401, "pair_token_required");
                }
                if crate::studio::echo(data).is_ok() {
                    return (200, json!({"ok":true}));
                }
                if self.state.is_some() {
                    let policy =
                        json!({"media":self.media,"shortcuts":self.shortcuts,"audio":self.audio});
                    return match crate::platform::dispatch(&policy, data) {
                        Ok(()) => (200, json!({"ok":true})),
                        Err((code, message)) => err(code, message),
                    };
                }
                return err(403, "actions_disabled");
            }
        }
        err(404, "not_found")
    }
}
pub type Shared = Arc<Mutex<Legacy>>;
pub async fn run_local(
    folder: &std::path::Path,
    ready: impl FnOnce(Shared),
    stop: tokio::sync::oneshot::Receiver<()>,
) -> Result<()> {
    let tcp = tokio::net::TcpListener::bind("127.0.0.1:8765").await?;
    let udp = UdpSocket::bind("127.0.0.1:8766").await?;
    let state = Arc::new(Mutex::new(Legacy::open(crate::state::Owner::acquire(
        folder,
    )?)?));
    ready(state.clone());
    tokio::select! {
        result=axum::serve(tcp,router(state))=>result?,
        result=discover(udp,8765)=>result?,
        _=stop=>{}
    }
    Ok(())
}
async fn request(
    State(s): State<Shared>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let data = if body.is_empty() {
        json!({})
    } else {
        match deck_core::parse(&body) {
            Ok(v) if v.is_object() => v,
            _ => {
                return (
                    StatusCode::BAD_REQUEST,
                    axum::Json(json!({"ok":false,"error":"invalid_json"})),
                )
                    .into_response();
            }
        }
    };
    let (code, response) = s.lock().unwrap().route(uri.path(), method, &headers, &data);
    (StatusCode::from_u16(code).unwrap(), axum::Json(response)).into_response()
}
pub fn router(state: Shared) -> Router {
    Router::new()
        .fallback(any(request))
        .layer(DefaultBodyLimit::max(32768))
        .with_state(state)
}
pub async fn discover(socket: UdpSocket, port: u16) -> Result<()> {
    ensure!(socket.local_addr()?.ip().is_loopback(), "loopback only");
    let mut buffer = [0; 512];
    loop {
        let (size, peer) = socket.recv_from(&mut buffer).await?;
        if peer.ip().is_loopback() && buffer[..size].starts_with(MAGIC) {
            let reply = json!({"ok":true,"ip":Ipv4Addr::LOCALHOST,"port":port,"agent_os":os()});
            socket.send_to(reply.to_string().as_bytes(), peer).await?;
        }
    }
}
pub async fn serve() -> Result<()> {
    let tcp = tokio::net::TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 8765))).await?;
    let udp = UdpSocket::bind("127.0.0.1:8766").await?;
    println!("ready");
    std::io::Write::flush(&mut std::io::stdout())?;
    let state = Shared::default();
    let db = state.clone();
    let console = tokio::task::spawn_blocking(move || {
        for line in std::io::stdin().lines() {
            let Ok(line) = line else { break };
            if line == "quit" {
                break;
            }
            let mut db = db.lock().unwrap();
            if line == "unpair" {
                *db = Legacy::default();
                continue;
            }
            if let Some((op, code)) = line.split_once(' ')
                && matches!(op, "approve" | "reject")
                && db.respond(code, op == "approve").is_ok()
            {
                println!("ok");
            } else {
                eprintln!("Use approve CODE, reject CODE, unpair or quit");
            }
        }
    });
    tokio::select! {
        result=axum::serve(tcp,router(state))=>result?,
        result=discover(udp,8765)=>result?,
        result=console=>result?,
    }
    Ok(())
}

/// The preview exercises the outbound Mac Bridge contract against a local
/// Android fixture only. It does not run discovery, ADB or input injection.
pub async fn bridge_once(port: u16, token: &str) -> Result<Option<Value>> {
    use http_body_util::{BodyExt, Full, Limited};
    use hyper::{Request, body::Bytes, client::conn::http1};
    use hyper_util::rt::TokioIo;
    use tokio::{net::TcpStream, time::timeout};
    ensure!(!token.trim().is_empty(), "missing pairing");
    let address = SocketAddr::from(([127, 0, 0, 1], port));
    let mut action = None;
    for (method, path, body, seconds) in [
        ("GET", "/health", String::new(), 5),
        ("POST", "/state", "{}".to_string(), 5),
        ("GET", "/action/next", String::new(), 63),
    ] {
        let raw = timeout(Duration::from_secs(seconds), async {
            let stream = TcpStream::connect(address).await?;
            let (mut sender, conn) = http1::handshake(TokioIo::new(stream)).await?;
            let request = Request::builder()
                .method(method)
                .uri(path)
                .header("Host", address.to_string())
                .header("X-DeckBridge-Pair-Token", token)
                .header("Content-Type", "application/json")
                .header("Connection", "close")
                .body(Full::new(Bytes::from(body)))?;
            let transport = tokio::spawn(conn);
            let response = sender.send_request(request).await?;
            ensure!(
                response.status() == StatusCode::OK,
                "bridge rejected request"
            );
            let bytes = Limited::new(response.into_body(), 32768)
                .collect()
                .await
                .map_err(|_| anyhow::anyhow!("invalid bridge body"))?
                .to_bytes();
            drop(sender);
            transport.await??;
            Ok::<_, anyhow::Error>(bytes)
        })
        .await??;
        if method == "GET" {
            let payload = deck_core::parse(&raw)?;
            ensure!(payload["ok"] == true, "bridge error");
            if path == "/action/next" && !payload["action"].is_null() {
                ensure!(payload["action"].is_object(), "invalid action");
                action = Some(payload["action"].clone());
            }
        }
    }
    Ok(action)
}

#[tokio::test]
async fn outbound_only_uses_the_paired_loopback_and_preserves_direction() -> Result<()> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    let secret = uuid::Uuid::new_v4().to_string();
    let expected = secret.clone();
    let app = Router::new().fallback(any(move |headers: HeaderMap, uri: Uri, method: Method| {
        let expected = expected.clone();
        async move {
            assert!(headers["X-DeckBridge-Pair-Token"] == expected);
            match (method, uri.path()) {
                (Method::GET, "/health") | (Method::POST, "/state") => {
                    axum::Json(json!({"ok":true}))
                }
                (Method::GET, "/action/next") => {
                    axum::Json(json!({"ok":true,"action":{"type":"test_echo"}}))
                }
                _ => panic!("unexpected method or path"),
            }
        }
    }));
    let task = tokio::spawn(async move { axum::serve(listener, app).await });
    assert!(bridge_once(port, "").await.is_err());
    assert_eq!(
        bridge_once(port, &secret).await?,
        Some(json!({"type":"test_echo"}))
    );
    task.abort();
    Ok(())
}

#[test]
fn claim_requires_local_approval_and_matches_device() {
    let mut db = Legacy::default();
    let qr = db.create(QR).unwrap();
    let code = qr["pairing_code"].as_str().unwrap();
    assert!(db.respond(code, true).is_err());
    let path = format!(
        "/v1/pairing/sessions/{}/claim",
        qr["session_id"].as_str().unwrap()
    );
    for (device, status) in [("one", 200), ("one", 200), ("two", 409)] {
        assert_eq!(
            db.route(
                &path,
                Method::POST,
                &HeaderMap::new(),
                &json!({"mobile_device_id":device})
            )
            .0,
            status
        );
    }

    #[test]
    fn pairing_survives_only_in_selected_preview_folder() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let open = || Legacy::open(crate::state::Owner::acquire(dir.path())?);
        let mut db = open()?;
        let s = db.create("test")?;
        db.respond(s["pairing_code"].as_str().unwrap(), true)?;
        let old = db.token.take();
        drop(db);
        let mut restored = open()?;
        assert!(restored.paired() && restored.token == old);
        assert!(!restored.media && !restored.shortcuts && !restored.audio);
        restored.unpair()?;
        drop(restored);
        assert!(!open()?.paired());
        Ok(())
    }
    db.respond(code, true).unwrap();
    assert!(db.token.is_some());
    assert!(db.respond(code, true).is_err());
}
