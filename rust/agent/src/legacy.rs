//! Classic listeners stay on loopback. Only the local operator can approve a link.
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
    bridge: Option<tokio::sync::watch::Sender<Option<SocketAddr>>>,
    pub bridge_status: &'static str,
    pub last_result: Option<u16>,
    pairing_port: Option<u16>,
    last_contact: Option<Instant>,
    recent: Vec<Value>,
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
        self.stop_bridge();
        *self = Self {
            state: self.state.take(),
            bridge: self.bridge.take(),
            pairing_port: self.pairing_port,
            ..Self::default()
        };
        Ok(())
    }
    pub fn paired(&self) -> bool {
        self.token.is_some()
    }
    pub fn port(&self) -> u16 {
        self.pairing_port.unwrap_or(8765)
    }
    pub fn bridge_active(&self) -> bool {
        self.bridge
            .as_ref()
            .is_some_and(|sender| sender.borrow().is_some())
    }
    pub fn start_bridge(&mut self, ip: Ipv4Addr) -> Result<()> {
        ensure!(
            cfg!(target_os = "macos") && self.paired(),
            "Mac vinculado requerido"
        );
        ensure!(
            ip.is_loopback()
                || ip.is_private()
                || (ip.octets()[0] == 100 && (64..=127).contains(&ip.octets()[1])),
            "IPv4 privada requerida"
        );
        ensure!(!self.bridge_active(), "Bridge activo");
        self.bridge
            .as_ref()
            .context("Bridge detenido")?
            .send(Some(SocketAddr::from((ip, 8767))))?;
        self.bridge_status = "Conectando";
        Ok(())
    }
    pub fn stop_bridge(&mut self) {
        if let Some(sender) = &self.bridge {
            sender.send_replace(None);
        }
        self.bridge_status = "";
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
            "deckbridge://pair?h=127.0.0.1&p={}&v=1&sid={}",
            self.port(),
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
        self.stop_bridge();
        self.last_result = None;
        self.last_contact = None;
        self.recent.clear();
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
        let valid = headers.get_all("X-DeckBridge-Pair-Token").iter().count() == 1
            && token
                .zip(self.token.as_ref())
                .is_some_and(|(a, b)| bool::from(a.as_bytes().ct_eq(b.as_bytes())));
        let err = crate::state::error;
        let discovery = self.pairing_port.is_none();
        if method == Method::GET {
            if path == "/v1/pairing/host/status" {
                return (
                    200,
                    json!({"ok":true,"agent_pairing_state":label,"paired_device":self.paired}),
                );
            }
            if path == "/health" {
                if valid {
                    self.last_contact = Some(Instant::now());
                }
                let mut p = json!({"agent_state":label,"paired":paired,"action_requires_pair_token":paired});
                if token.is_some() {
                    p["pair_token_valid"] = valid.into();
                }
                return (
                    200,
                    json!({"ok":true,"agent_os":os(),"pairing":p,"lan_discovery":{"listening":discovery}}),
                );
            }
            if path == "/api/status" {
                let elapsed = self.last_contact.map(|t| t.elapsed().as_secs());
                let status = match (paired, pending) {
                    (true, _) if elapsed.is_some_and(|s| s < 45) => "connected",
                    (true, _) => "paired",
                    (_, true) => "waiting_for_pairing",
                    _ => "idle",
                };
                let age = elapsed.map(|s| {
                    if s < 60 {
                        format!("hace {s} s")
                    } else {
                        format!("hace {} m", s / 60)
                    }
                });
                let name = self
                    .paired
                    .as_ref()
                    .and_then(|v| v["mobile_display_name"].as_str());
                return (
                    200,
                    json!({"state":status,"device_name":name,"lan_ip":"127.0.0.1","port":self.port(),
                        "udp_ok":discovery,"last_actions":self.recent,"last_action_ago":age,
                        "accessibility_ok":crate::input::allowed(),"version":crate::studio::VERSION,
                        "update":{"update_available":null,"latest_version":null,"download_url":null}}),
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
            if matches!(
                path,
                "/api/pair"
                    | "/api/forget"
                    | "/v1/pairing/host/respond"
                    | "/v1/pairing/host/unpair"
            ) {
                return err(403, "local_operator_required");
            }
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
                self.last_contact = Some(Instant::now());
                if self.pairing_port.is_some() {
                    return err(403, "actions_disabled");
                }
                let result = if crate::studio::echo(data).is_ok() {
                    (200, json!({"ok":true}))
                } else if self.state.is_some() {
                    let policy =
                        json!({"media":self.media,"shortcuts":self.shortcuts,"audio":self.audio});
                    match crate::platform::dispatch(&policy, data) {
                        Ok(()) => (200, json!({"ok":true})),
                        Err((code, message)) => err(code, message),
                    }
                } else {
                    err(403, "actions_disabled")
                };
                self.last_result = Some(result.0);
                let (h, m, s) = time::OffsetDateTime::now_utc().to_hms();
                let kind = data["type"]
                    .as_str()
                    .filter(|t| {
                        matches!(
                            *t,
                            "test_echo"
                                | "key"
                                | "combo"
                                | "media"
                                | "audio_output_select"
                                | "volume_set"
                        )
                    })
                    .unwrap_or("other");
                self.recent.insert(0,json!({"time":format!("{h:02}:{m:02}:{s:02}"),"type":kind,"detail":"","ok":result.0==200}));
                self.recent.truncate(10);
                return result;
            }
        }
        err(404, "not_found")
    }
}
pub type Shared = Arc<Mutex<Legacy>>;
pub async fn run_local(
    folder: &std::path::Path,
    pairing_only: bool,
    ready: impl FnOnce(Shared),
    stop: tokio::sync::oneshot::Receiver<()>,
) -> Result<()> {
    if pairing_only {
        let tcp = tokio::net::TcpListener::bind("127.0.0.1:18767").await?;
        let state = Arc::new(Mutex::new(Legacy {
            pairing_port: Some(18767),
            ..Default::default()
        }));
        ready(state.clone());
        tokio::select! {
            result=axum::serve(tcp,router(state))=>result?,
            _=stop=>{}
        }
        return Ok(());
    }
    let tcp = tokio::net::TcpListener::bind("127.0.0.1:8765").await?;
    let udp = UdpSocket::bind("127.0.0.1:8766").await?;
    let state = Arc::new(Mutex::new(Legacy::open(crate::state::Owner::acquire(
        folder,
    )?)?));
    let (control, receiver) = tokio::sync::watch::channel(None);
    state.lock().unwrap().bridge = Some(control);
    ready(state.clone());
    tokio::select! {
        result=bridge_loop(state.clone(),receiver)=>result?,
        result=axum::serve(tcp,router(state.clone()))=>result?,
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
    let (code, response) =
        s.lock()
            .unwrap()
            .route(uri.path().trim_end_matches('/'), method, &headers, &data);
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
pub async fn serve(pairing_only: bool) -> Result<()> {
    let db = Legacy {
        pairing_port: pairing_only.then_some(18765),
        ..Default::default()
    };
    let tcp = tokio::net::TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], db.port()))).await?;
    let udp = if pairing_only {
        None
    } else {
        Some(UdpSocket::bind("127.0.0.1:8766").await?)
    };
    println!("ready");
    std::io::Write::flush(&mut std::io::stdout())?;
    let state = Arc::new(Mutex::new(db));
    let db = state.clone();
    let console = tokio::task::spawn_blocking(move || {
        for line in std::io::stdin().lines() {
            let Ok(line) = line else { break };
            let line = line.trim();
            if matches!(line, "quit" | "q") {
                break;
            }
            let mut db = db.lock().unwrap();
            if matches!(line, "unpair" | "u") {
                db.unpair()?;
                println!("ok");
                continue;
            }
            if matches!(line, "s" | "status") {
                println!(
                    "{}",
                    db.route("/api/status", Method::GET, &HeaderMap::new(), &json!({}))
                        .1
                );
                continue;
            }
            if let Some((op, code)) = line.split_once(' ')
                && matches!(op, "approve" | "reject" | "a" | "r")
                && db.respond(code, matches!(op, "approve" | "a")).is_ok()
            {
                println!("ok");
            } else {
                eprintln!("Use s, a CODE, r CODE, u or q");
            }
        }
        Ok::<_, anyhow::Error>(())
    });
    tokio::select! {
        result=axum::serve(tcp,router(state))=>result?,
        result=async {discover(udp.unwrap(),8765).await}, if !pairing_only=>result?,
        result=console=>result??,
    }
    Ok(())
}

#[derive(Debug)]
struct PairingRejected;
impl std::fmt::Display for PairingRejected {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Android rejected pairing")
    }
}
impl std::error::Error for PairingRejected {}

async fn exchange(address: SocketAddr, token: &str, path: &str, body: String) -> Result<Value> {
    use http_body_util::{BodyExt, Full, Limited};
    use hyper::{Request, body::Bytes, client::conn::http1};
    use hyper_util::rt::TokioIo;
    use tokio::{net::TcpStream, time::timeout};
    ensure!(!token.trim().is_empty(), "missing pairing");
    let seconds = if path == "/action/next" { 63 } else { 5 };
    let method = if path == "/state" { "POST" } else { "GET" };
    let raw = timeout(Duration::from_secs(seconds), async {
        let stream = TcpStream::connect(address).await?;
        let (mut sender, conn) = http1::handshake(TokioIo::new(stream)).await?;
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .header("Host", address.to_string())
            .header("Content-Type", "application/json")
            .header("Connection", "close");
        if path != "/health" {
            request = request.header("X-DeckBridge-Pair-Token", token);
        }
        let request = request.body(Full::new(Bytes::from(body)))?;
        let transfer = async move {
            let response = sender.send_request(request).await?;
            if matches!(
                response.status(),
                StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN
            ) {
                return Err(PairingRejected.into());
            }
            ensure!(
                response.status() == StatusCode::OK,
                "bridge rejected request"
            );
            let bytes = Limited::new(response.into_body(), 32768)
                .collect()
                .await
                .map_err(|_| anyhow::anyhow!("invalid bridge body"))?
                .to_bytes();
            Ok::<_, anyhow::Error>(bytes)
        };
        // Dropping this future must also close an outstanding long poll.
        let (bytes, ()) =
            tokio::try_join!(transfer, async { conn.await.map_err(anyhow::Error::from) })?;
        Ok::<_, anyhow::Error>(bytes)
    })
    .await??;
    let payload = deck_core::parse(&raw)?;
    ensure!(payload["ok"] == true, "bridge error");
    Ok(payload)
}

async fn bridge_loop(
    state: Shared,
    mut control: tokio::sync::watch::Receiver<Option<SocketAddr>>,
) -> Result<()> {
    loop {
        let address = *control.borrow_and_update();
        if let Some(address) = address {
            let token = state.lock().unwrap().token.clone();
            let Some(token) = token else {
                control.changed().await?;
                continue;
            };
            let mut backoff = 1;
            loop {
                tokio::select! {
                    biased;
                    changed=control.changed()=>{changed?; break;}
                    result=bridge_session(&state,address,&token,&mut backoff)=>{
                        let Err(error)=result else {break};
                        let mut db=state.lock().unwrap();
                        if error.is::<PairingRejected>() && db.bridge_active() {
                            db.stop_bridge();
                            db.bridge_status="Vínculo rechazado · Comprueba el teléfono";
                            break;
                        }
                        if db.bridge_active() {db.bridge_status="Sin conexión · Reintentando";}
                    }
                }
                tokio::select! {
                    changed=control.changed()=>{changed?; break;}
                    _=tokio::time::sleep(Duration::from_secs(backoff))=>{}
                }
                backoff = (backoff * 2).min(10);
            }
        } else {
            control.changed().await?;
        }
    }
}

async fn bridge_session(
    state: &Shared,
    address: SocketAddr,
    token: &str,
    backoff: &mut u64,
) -> Result<()> {
    let health = exchange(address, token, "/health", String::new()).await?;
    ensure!(
        health["device"] == "android" && health["bridge_port"] == 8767,
        "paired Android required"
    );
    if health["paired"] != true {
        return Err(PairingRejected.into());
    }
    let mut last = None;
    let mut refresh = tokio::time::interval(Duration::from_secs(5));
    refresh.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    refresh.tick().await;
    loop {
        let poll = exchange(address, token, "/action/next", String::new());
        tokio::pin!(poll);
        loop {
            let audio = state.lock().unwrap().audio;
            let outputs = if audio {
                tokio::task::spawn_blocking(|| {
                    crate::platform::audio(&json!({"type":"status","outputs":true}))
                })
                .await?
                .ok()
            } else {
                None
            };
            let snapshot = match outputs {
                Some(list) => json!({"audio_outputs":list}),
                None => json!({}),
            };
            if last.as_ref() != Some(&snapshot) {
                // Android reads Content-Length UTF-8 bytes through a character reader.
                let body = crate::state::ascii_json(&snapshot)?;
                exchange(address, token, "/state", body).await?;
                last = Some(snapshot);
                let mut db = state.lock().unwrap();
                ensure!(
                    db.bridge_active() && db.token.as_deref() == Some(token),
                    "bridge stopped"
                );
                db.bridge_status = "Conectado";
            }
            let reply = tokio::select! {
                response=&mut poll=>response?,
                _=refresh.tick()=>continue,
            };
            *backoff = 1;
            let action = reply.get("action").context("missing action")?;
            if action.is_null() {
                break;
            }
            ensure!(action.is_object(), "invalid action");
            let mut headers = HeaderMap::new();
            headers.insert("X-DeckBridge-Pair-Token", token.parse()?);
            let mut db = state.lock().unwrap();
            ensure!(
                db.bridge_active() && db.token.as_deref() == Some(token),
                "bridge stopped"
            );
            db.route("/action", Method::POST, &headers, action);
            break;
        }
    }
}

#[tokio::test]
async fn rejected_bridge_stops_until_local_consent() -> Result<()> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let app = Router::new().fallback(any(|uri: Uri| async move {
        if uri.path() == "/health" {
            axum::Json(json!({"ok":true,"device":"android","bridge_port":8767,"paired":true}))
                .into_response()
        } else {
            StatusCode::UNAUTHORIZED.into_response()
        }
    }));
    let server = tokio::spawn(async move { axum::serve(listener, app).await });
    let (tx, rx) = tokio::sync::watch::channel(Some(address));
    let state = Arc::new(Mutex::new(Legacy {
        token: Some(uuid::Uuid::new_v4().to_string()),
        bridge: Some(tx),
        ..Default::default()
    }));
    let worker = tokio::spawn(bridge_loop(state.clone(), rx));
    tokio::time::timeout(Duration::from_secs(5), async {
        while state.lock().unwrap().bridge_active() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await?;
    assert!(state.lock().unwrap().paired());
    worker.abort();
    server.abort();
    Ok(())
}

#[tokio::test]
async fn desktop_test_releases_its_only_listener_and_never_enables_actions() -> Result<()> {
    let dir = tempfile::tempdir()?;
    for _ in 0..2 {
        let (stop, exit) = tokio::sync::oneshot::channel();
        run_local(
            dir.path(),
            true,
            |shared| {
                let mut db = shared.lock().unwrap();
                assert!(db.qr().unwrap().contains("&p=18767&"));
                let session = db.create("fixture").unwrap();
                db.respond(session["pairing_code"].as_str().unwrap(), true)
                    .unwrap();
                let mut headers = HeaderMap::new();
                headers.insert(
                    "X-DeckBridge-Pair-Token",
                    db.token.as_ref().unwrap().parse().unwrap(),
                );
                assert_eq!(
                    db.route(
                        "/action",
                        Method::POST,
                        &headers,
                        &json!({"type":"test_echo"})
                    )
                    .0,
                    403
                );
                stop.send(()).unwrap();
            },
            exit,
        )
        .await?;
    }
    assert!(dir.path().read_dir()?.next().is_none());
    Ok(())
}

#[tokio::test]
async fn outbound_only_uses_the_paired_loopback_and_preserves_direction() -> Result<()> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let secret = uuid::Uuid::new_v4().to_string();
    let expected = secret.clone();
    let (tx, mut events) = tokio::sync::mpsc::unbounded_channel();
    let polls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let app = Router::new().fallback(any(
        move |headers: HeaderMap, uri: Uri, method: Method, body: Bytes| {
            let tx = tx.clone();
            let polls = polls.clone();
            let expected = expected.clone();
            async move {
                if uri.path() == "/health" {
                    assert!(!headers.contains_key("X-DeckBridge-Pair-Token"));
                } else {
                    assert!(headers["X-DeckBridge-Pair-Token"] == expected);
                }
                tx.send(uri.path().to_owned()).unwrap();
                match (method, uri.path()) {
                    (Method::GET, "/health") => axum::Json(
                        json!({"ok":true,"device":"android","bridge_port":8767,"paired":true}),
                    ),
                    (Method::POST, "/state") => {
                        assert_eq!(deck_core::parse(&body).unwrap(), json!({}));
                        axum::Json(json!({"ok":true}))
                    }
                    (Method::GET, "/action/next") => {
                        match polls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) {
                            0 => axum::Json(json!({"ok":false})),
                            1 => axum::Json(json!({"ok":true,"action":null})),
                            2 => axum::Json(json!({"ok":true,"action":{"type":"test_echo"}})),
                            _ => std::future::pending().await,
                        }
                    }
                    _ => panic!("unexpected method or path"),
                }
            }
        },
    ));
    let task = tokio::spawn(async move { axum::serve(listener, app).await });
    assert!(
        exchange(address, "", "/health", String::new())
            .await
            .is_err()
    );
    let (sender, receiver) = tokio::sync::watch::channel(Some(address));
    let state = Arc::new(Mutex::new(Legacy {
        token: Some(secret),
        bridge: Some(sender.clone()),
        ..Default::default()
    }));
    let worker = tokio::spawn(bridge_loop(state.clone(), receiver));
    for path in [
        "/health",
        "/state",
        "/action/next",
        "/health",
        "/state",
        "/action/next",
        "/action/next",
        "/action/next",
    ] {
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(5), events.recv())
                .await?
                .as_deref(),
            Some(path)
        );
    }
    assert_eq!(state.lock().unwrap().last_result, Some(200));
    state.lock().unwrap().unpair()?;
    assert!(
        tokio::time::timeout(Duration::from_millis(150), events.recv())
            .await
            .is_err()
    );
    worker.abort();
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

    db.respond(code, true).unwrap();
    assert!(db.token.is_some());
    assert!(db.respond(code, true).is_err());
}

#[test]
fn pairing_survives_only_in_selected_preview_folder() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let open = || Legacy::open(crate::state::Owner::acquire(dir.path())?);
    let mut db = open()?;
    let s = db.create("test")?;
    db.respond(s["pairing_code"].as_str().unwrap(), true)?;
    db.media = true;
    db.shortcuts = true;
    db.audio = true;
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
