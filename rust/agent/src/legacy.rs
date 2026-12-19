//! Only the local operator can enable private LAN mode or approve a link.
use anyhow::{Context, Result, ensure};
use axum::{
    Router,
    body::Bytes,
    extract::{ConnectInfo, DefaultBodyLimit, State},
    http::{HeaderMap, Method, StatusCode, Uri},
    response::{IntoResponse, Response},
    routing::any,
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    net::{Ipv4Addr, SocketAddr, SocketAddrV4},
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
#[derive(Clone, Copy)]
pub struct Classic {
    pub http: SocketAddrV4,
    pub udp: u16,
}
impl Default for Classic {
    fn default() -> Self {
        Self {
            http: SocketAddrV4::new(Ipv4Addr::LOCALHOST, 8765),
            udp: 8766,
        }
    }
}
impl Classic {
    pub fn validate(self) -> Result<Self> {
        ensure!(
            self.http.ip().is_private() || self.http.ip().is_loopback(),
            "Usa una IPv4 privada o local para el modo clásico"
        );
        ensure!(
            self.http.port() >= 1024 && self.udp >= 1024,
            "Usa puertos entre 1024 y 65535"
        );
        Ok(self)
    }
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
    adb_serial: Option<String>,
    pub saved_peer: Option<Ipv4Addr>,
    pub bridge_status: &'static str,
    pub last_result: Option<u16>,
    pairing_port: Option<u16>,
    binding: Classic,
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
            db.saved_peer = record
                .as_object_mut()
                .unwrap()
                .remove("bridge_ipv4")
                .and_then(|v| v.as_str()?.parse().ok())
                .filter(private_peer);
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
            binding: self.binding,
            ..Self::default()
        };
        Ok(())
    }
    pub fn paired(&self) -> bool {
        self.token.is_some()
    }
    pub fn port(&self) -> u16 {
        self.pairing_port.unwrap_or(self.binding.http.port())
    }
    pub fn address(&self) -> SocketAddrV4 {
        SocketAddrV4::new(*self.binding.http.ip(), self.port())
    }
    pub fn bridge_active(&self) -> bool {
        self.bridge
            .as_ref()
            .is_some_and(|sender| sender.borrow().is_some())
    }
    pub fn start_bridge(&mut self, ip: Ipv4Addr, serial: &str) -> Result<()> {
        ensure!(
            cfg!(target_os = "macos") && self.paired(),
            "Mac vinculado requerido"
        );
        ensure!(private_peer(&ip), "IPv4 privada requerida");
        ensure!(
            serial.is_empty() || (ip == Ipv4Addr::LOCALHOST && valid_serial(serial)),
            "ADB requiere 127.0.0.1 y un número de serie USB"
        );
        ensure!(!self.bridge_active(), "Bridge activo");
        self.adb_serial = (!serial.is_empty()).then(|| serial.to_owned());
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
        self.adb_serial = None;
    }
    fn remember_peer(&mut self, ip: Ipv4Addr) -> Result<()> {
        if self.saved_peer == Some(ip) || ip.is_loopback() {
            return Ok(());
        }
        let owner = self.state.as_ref().context("missing local state")?;
        let mut record = self.paired.clone().context("missing link")?;
        record["bridge_ipv4"] = ip.to_string().into();
        record["pair_token"] = self.token.as_deref().context("missing pairing")?.into();
        write_record(owner, &record)?;
        self.saved_peer = Some(ip);
        Ok(())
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
            "deckbridge://pair?h={}&p={}&v=1&sid={}",
            self.address().ip(),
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
            record["pair_token"] = token.clone().into();
            write_record(owner, &record)?;
            record.as_object_mut().unwrap().remove("pair_token");
        }
        self.paired = Some(record);
        self.saved_peer = None;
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
        if !self.binding.http.ip().is_loopback()
            && (path.starts_with("/api/") || path.starts_with("/v1/pairing/host/"))
        {
            return err(403, "local_operator_required");
        }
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
                    json!({"state":status,"device_name":name,"lan_ip":self.address().ip(),"port":self.port(),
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
fn write_record(owner: &crate::state::Owner, record: &Value) -> Result<()> {
    use std::io::Write;
    let mut tmp = tempfile::NamedTempFile::new_in(&owner.folder)?;
    tmp.write_all(&serde_json::to_vec(record)?)?;
    tmp.as_file().sync_all()?;
    tmp.persist(owner.folder.join("paired_device.json"))?;
    Ok(())
}

fn private_peer(ip: &Ipv4Addr) -> bool {
    ip.is_loopback()
        || ip.is_private()
        || (ip.octets()[0] == 100 && (64..=127).contains(&ip.octets()[1]))
}
fn valid_serial(serial: &str) -> bool {
    (1..=128).contains(&serial.len())
        && serial
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
        && !serial.starts_with('-')
}
fn verified_forward(output: &str, serial: &str) -> bool {
    let mut mappings = output
        .lines()
        .map(|line| line.split_whitespace().collect::<Vec<_>>())
        .filter(|row| row.get(1) == Some(&"tcp:8767"));
    valid_serial(serial)
        && mappings
            .next()
            .is_some_and(|row| row == [serial, "tcp:8767", "tcp:8767"])
        && mappings.next().is_none()
}
async fn check_forward(serial: &str) -> Result<()> {
    use std::process::Stdio;
    let adb = ["/opt/homebrew/bin/adb", "/usr/local/bin/adb"]
        .into_iter()
        .find(|p| std::path::Path::new(p).is_file())
        .context("ADB no disponible")?;
    let output = tokio::time::timeout(
        Duration::from_secs(4),
        tokio::process::Command::new(adb)
            .args(["-s", serial, "forward", "--list"])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .output(),
    )
    .await??;
    ensure!(
        output.status.success() && verified_forward(std::str::from_utf8(&output.stdout)?, serial),
        "ADB no verificado"
    );
    Ok(())
}
pub type Shared = Arc<Mutex<Legacy>>;
pub async fn run_classic(
    folder: &std::path::Path,
    binding: Classic,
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
            result=axum::serve(tcp,router(state).into_make_service_with_connect_info::<SocketAddr>())=>result?,
            _=stop=>{}
        }
        return Ok(());
    }
    let binding = binding.validate()?;
    let tcp = tokio::net::TcpListener::bind(binding.http).await?;
    // Broadcast packets target the subnet, not the interface unicast address.
    let udp_ip = if binding.http.ip().is_loopback() {
        *binding.http.ip()
    } else {
        Ipv4Addr::UNSPECIFIED
    };
    let udp = UdpSocket::bind((udp_ip, binding.udp)).await?;
    let state = Arc::new(Mutex::new(Legacy::open(crate::state::Owner::acquire(
        folder,
    )?)?));
    let (control, receiver) = tokio::sync::watch::channel(None);
    {
        let mut db = state.lock().unwrap();
        db.binding = binding;
        db.bridge = Some(control);
    }
    ready(state.clone());
    tokio::select! {
        result=bridge_loop(state.clone(),receiver)=>result?,
        result=axum::serve(tcp,router(state.clone()).into_make_service_with_connect_info::<SocketAddr>())=>result?,
        result=discover(udp,binding.http)=>result?,
        _=stop=>{}
    }
    Ok(())
}
async fn request(
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    State(s): State<Shared>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if !matches!(peer,SocketAddr::V4(p) if p.ip().is_private() || p.ip().is_loopback()) {
        return StatusCode::FORBIDDEN.into_response();
    }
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
async fn discover(socket: UdpSocket, http: SocketAddrV4) -> Result<()> {
    let mut buffer = [0; 512];
    loop {
        let (size, peer) = socket.recv_from(&mut buffer).await?;
        if !buffer[..size].starts_with(MAGIC) {
            continue;
        }
        let SocketAddr::V4(from) = peer else { continue };
        if http.ip().is_loopback() {
            if !from.ip().is_loopback() {
                continue;
            }
        } else {
            if !from.ip().is_private() {
                continue;
            }
            // UDP connect selects a route without sending a probe packet.
            let route = std::net::UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
            if route.connect(peer).is_err() || route.local_addr()?.ip() != *http.ip() {
                continue;
            }
        }
        let reply = json!({"ok":true,"ip":http.ip(),"port":http.port(),"agent_os":os()});
        socket.send_to(reply.to_string().as_bytes(), peer).await?;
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
        result=axum::serve(tcp,router(state).into_make_service_with_connect_info::<SocketAddr>())=>result?,
        result=async {discover(udp.unwrap(),Classic::default().http).await}, if !pairing_only=>result?,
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

async fn forward_ready(state: &Shared, serial: Option<&str>) -> bool {
    if let Some(serial) = serial
        && check_forward(serial).await.is_err()
    {
        let mut db = state.lock().unwrap();
        db.stop_bridge();
        db.bridge_status = "ADB no verificado · Revisa la serie y el reenvío 8767";
        return false;
    }
    true
}

async fn bridge_session(
    state: &Shared,
    address: SocketAddr,
    token: &str,
    backoff: &mut u64,
) -> Result<()> {
    let serial = state.lock().unwrap().adb_serial.clone();
    if !forward_ready(state, serial.as_deref()).await {
        return Ok(());
    }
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
        let poll = async {
            if !forward_ready(state, serial.as_deref()).await {
                anyhow::bail!("ADB mapping changed");
            }
            exchange(address, token, "/action/next", String::new()).await
        };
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
                if !forward_ready(state, serial.as_deref()).await {
                    return Ok(());
                }
                {
                    let db = state.lock().unwrap();
                    if !db.bridge_active() || db.token.as_deref() != Some(token) {
                        return Ok(());
                    }
                    if db.audio != audio {
                        continue;
                    }
                }
                exchange(address, token, "/state", body).await?;
                last = Some(snapshot);
                let mut db = state.lock().unwrap();
                ensure!(
                    db.bridge_active() && db.token.as_deref() == Some(token),
                    "bridge stopped"
                );
                db.bridge_status = if let SocketAddr::V4(addr) = address
                    && db.remember_peer(*addr.ip()).is_err()
                {
                    "Conectado · No se pudo guardar el destino"
                } else {
                    "Conectado"
                };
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
        run_classic(
            dir.path(),
            Classic::default(),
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
fn classic_lan_uses_selected_ip_and_keeps_operator_routes_private() -> Result<()> {
    for invalid in ["0.0.0.0:8765", "203.0.113.10:8765", "192.168.1.5:0"] {
        assert!(
            Classic {
                http: invalid.parse()?,
                udp: 8766
            }
            .validate()
            .is_err()
        );
    }
    let mut db = Legacy {
        binding: Classic {
            http: "192.168.1.5:29000".parse()?,
            udp: 29001,
        }
        .validate()?,
        ..Default::default()
    };
    assert!(
        db.qr()?
            .starts_with("deckbridge://pair?h=192.168.1.5&p=29000&v=1&sid=")
    );
    for path in [
        "/api/status",
        "/v1/pairing/host/status",
        "/v1/pairing/host/qr-sessions",
    ] {
        assert_eq!(
            db.route(path, Method::GET, &HeaderMap::new(), &json!({})).0,
            403
        );
    }
    assert_eq!(
        db.route(
            "/action",
            Method::POST,
            &HeaderMap::new(),
            &json!({"type":"test_echo"})
        )
        .0,
        401
    );
    Ok(())
}

#[tokio::test]
async fn custom_discovery_ignores_unrelated_datagrams() -> Result<()> {
    let socket = UdpSocket::bind("127.0.0.1:0").await?;
    let addr = socket.local_addr()?;
    let peer = UdpSocket::bind("127.0.0.1:0").await?;
    let worker = tokio::spawn(discover(socket, "127.0.0.1:29002".parse()?));
    let mut buf = [0; 512];
    peer.send_to(b"unrelated", addr).await?;
    assert!(
        tokio::time::timeout(Duration::from_millis(100), peer.recv_from(&mut buf))
            .await
            .is_err()
    );
    peer.send_to(MAGIC, addr).await?;
    let (size, source) =
        tokio::time::timeout(Duration::from_secs(3), peer.recv_from(&mut buf)).await??;
    assert_eq!(source, addr);
    assert_eq!(
        deck_core::parse(&buf[..size])?,
        json!({"ok":true,"ip":"127.0.0.1","port":29002,"agent_os":os()})
    );
    worker.abort();
    Ok(())
}

#[test]
fn adb_requires_one_exact_usb_mapping() {
    let listing = "ABC tcp:8767 tcp:8767\n";
    assert!(verified_forward(listing, "ABC"));
    assert!(!verified_forward(listing, "DEF"));
    assert!(!verified_forward("ABC tcp:8767 tcp:1234", "ABC"));
    assert!(!verified_forward(&listing.repeat(2), "ABC"));
    assert!(!verified_forward("-d tcp:8767 tcp:8767", "-d"));
}

#[test]
fn pairing_survives_only_in_selected_data_folder() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let open = || Legacy::open(crate::state::Owner::acquire(dir.path())?);
    let mut db = open()?;
    let s = db.create("test")?;
    db.respond(s["pairing_code"].as_str().unwrap(), true)?;
    db.media = true;
    db.shortcuts = true;
    db.audio = true;
    let peer = "192.168.1.6".parse()?;
    db.remember_peer(peer)?;
    let old = db.token.take();
    drop(db);
    let mut restored = open()?;
    assert!(restored.paired() && restored.token == old);
    assert_eq!(restored.saved_peer, Some(peer));
    assert!(!restored.bridge_active());
    assert!(!restored.media && !restored.shortcuts && !restored.audio);
    restored.unpair()?;
    assert!(restored.saved_peer.is_none());
    drop(restored);
    assert!(!open()?.paired());
    Ok(())
}
