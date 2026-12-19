use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use deck_core::{digest, encode};
use fs2::FileExt;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use subtle::ConstantTimeEq;
use uuid::Uuid;

pub type Reply = (u16, Value);
pub fn error(code: u16, message: &str) -> Reply {
    (code, json!({"ok":false,"error":message}))
}

pub fn action_hash(action: &Value) -> Result<Vec<u8>> {
    let mut ordered = action.clone();
    ordered.sort_all_objects();
    Ok(Sha256::digest(ascii_json(&ordered)?).to_vec())
}

pub(crate) fn ascii_json(value: &Value) -> Result<String> {
    let mut ascii = String::new();
    for unit in serde_json::to_string(value)?.encode_utf16() {
        if unit < 127 {
            ascii.push(unit as u8 as char);
        } else {
            use std::fmt::Write;
            write!(ascii, "\\u{unit:04x}")?;
        }
    }
    Ok(ascii)
}

fn secret() -> String {
    URL_SAFE_NO_PAD.encode(rand::random::<[u8; 32]>())
}
pub struct Owner {
    pub folder: PathBuf,
    _lock: File,
}
impl Owner {
    pub fn acquire(path: &Path) -> Result<Self> {
        ensure!(
            path.is_dir() && !path.is_symlink(),
            "private data directory required"
        );
        let original = path.join(".deckbridge-native-preview");
        let marker = if original.try_exists()? {
            original
        } else {
            path.join(".deckbridge-agent")
        };
        ensure!(
            marker.is_file() || path.read_dir()?.next().is_none(),
            "choose an empty folder or a DeckBridge Agent data folder"
        );
        ensure!(!marker.is_symlink(), "invalid state marker");
        let file = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(marker)?;
        file.try_lock_exclusive().context("state already in use")?;
        Ok(Self {
            folder: path.to_owned(),
            _lock: file,
        })
    }
}

pub struct State {
    pub owner: Owner,
    pub host_id: String,
    db: Connection,
    invitation: Option<(Vec<u8>, Instant)>,
    pub shared: Option<Vec<u8>>,
    pub proposal: Option<Value>,
    pub pending: Option<Vec<u8>>,
    pub last_contact: Option<Instant>,
    pub media: bool,
    pub shortcuts: bool,
    pub audio: bool,
    pub last_result: Option<(u16, Instant)>,
    pub(crate) sensors: std::sync::Arc<std::sync::Mutex<()>>,
}
impl State {
    pub fn open(owner: Owner, host_id: String) -> Result<Self> {
        let db = Connection::open(owner.folder.join("studio.sqlite3"))?;
        db.execute_batch("PRAGMA synchronous=FULL;
            CREATE TABLE IF NOT EXISTS phone(host TEXT PRIMARY KEY,verifier BLOB NOT NULL);
            CREATE TABLE IF NOT EXISTS receipts(source TEXT,id TEXT,request BLOB NOT NULL,status INTEGER,error TEXT,PRIMARY KEY(source,id));")?;
        Ok(Self {
            owner,
            host_id,
            db,
            invitation: None,
            shared: None,
            proposal: None,
            pending: None,
            last_contact: None,
            media: false,
            shortcuts: false,
            audio: false,
            last_result: None,
            sensors: Default::default(),
        })
    }
    fn verifier(&self) -> Result<Option<Vec<u8>>> {
        Ok(self
            .db
            .query_row(
                "SELECT verifier FROM phone WHERE host=?",
                [&self.host_id],
                |row| row.get(0),
            )
            .optional()?)
    }
    pub fn paired(&self) -> Result<bool> {
        Ok(self.verifier()?.is_some())
    }
    pub fn invite(&mut self, addr: std::net::SocketAddr) -> Result<String> {
        ensure!(!self.paired()?, "phone already paired");
        let token = secret();
        self.invitation = Some((
            Sha256::digest(token.as_bytes()).to_vec(),
            Instant::now() + Duration::from_secs(120),
        ));
        Ok(format!(
            "deckbridge://studio?v=1&h={}&p={}&fp={}&invite={token}",
            addr.ip(),
            addr.port(),
            self.host_id
        ))
    }
    pub fn cancel(&mut self) {
        self.invitation = None;
    }
    pub fn remaining(&self) -> u64 {
        self.invitation.as_ref().map_or(0, |(_, end)| {
            end.saturating_duration_since(Instant::now())
                .as_secs_f64()
                .ceil() as u64
        })
    }
    pub fn pair(&mut self, data: &Value) -> Result<Reply> {
        let invalid = error(403, "invalid_invite");
        let Some((expected, expires)) = &self.invitation else {
            return Ok(invalid);
        };
        if Instant::now() >= *expires
            || !["mobile_device_id", "mobile_display_name", "invite"]
                .iter()
                .all(|k| {
                    data[*k]
                        .as_str()
                        .is_some_and(|s| (1..=256).contains(&s.trim().chars().count()))
                })
        {
            return Ok(invalid);
        }
        let presented = Sha256::digest(data["invite"].as_str().unwrap().as_bytes());
        if !bool::from(expected[..].ct_eq(&presented)) {
            return Ok(invalid);
        }
        self.cancel();
        let token = secret();
        let hash = Sha256::digest(token.as_bytes()).to_vec();
        if self.db.execute(
            "INSERT OR IGNORE INTO phone VALUES(?,?)",
            params![self.host_id, hash],
        )? != 1
        {
            return Ok(invalid);
        }
        Ok((200, json!({"ok":true,"token":token,"host_id":self.host_id})))
    }
    pub fn authenticate(&mut self, header: &str) -> Result<bool> {
        let (Some(value), Some(expected)) = (header.strip_prefix("Bearer "), self.verifier()?)
        else {
            return Ok(false);
        };
        let ok = bool::from(expected[..].ct_eq(&Sha256::digest(value.as_bytes())));
        if ok {
            self.last_contact = Some(Instant::now());
        }
        Ok(ok)
    }
    pub fn forget(&mut self) -> Result<()> {
        self.db
            .execute("DELETE FROM phone WHERE host=?", [&self.host_id])?;
        self.cancel();
        self.pending = None;
        self.shared = None;
        self.proposal = None;
        self.last_contact = None;
        self.media = false;
        self.shortcuts = false;
        self.audio = false;
        self.last_result = None;
        Ok(())
    }
    pub fn revision(&self) -> Option<String> {
        self.shared.as_deref().map(digest)
    }
    pub fn publish(&mut self, deck: Option<&Value>) -> Result<()> {
        ensure!(deck.is_none() || self.paired()?, "pair before sharing");
        self.shared = deck.map(encode).transpose()?;
        if self.pending.take().is_some()
            && let Some(p) = &mut self.proposal
        {
            p["status"] = "conflict".into();
        }
        Ok(())
    }
    pub fn propose(&mut self, body: &Value) -> Reply {
        if body
            .as_object()
            .is_none_or(|m| m.len() != 2 || !m.contains_key("base_revision"))
        {
            return error(400, "invalid_profile");
        }
        let Ok(raw) = encode(&body["profile"]) else {
            return error(400, "invalid_profile");
        };
        if body["base_revision"] != json!(self.revision()) {
            return error(409, "revision_conflict");
        }
        if self.pending.as_ref().is_some_and(|v| *v != raw) {
            return error(409, "pending_review");
        }
        let rev = digest(&raw);
        self.pending = Some(raw);
        self.proposal = Some(json!({"revision":rev,"status":"pending"}));
        (202, json!({"ok":true,"pending":true,"revision":rev}))
    }
    pub fn review(&mut self, revision: &str, accept: bool) -> Result<()> {
        let bytes = self.pending.as_ref().context("nothing pending")?;
        ensure!(
            self.paired()? && digest(bytes) == revision,
            "proposal changed"
        );
        if accept {
            let path = self
                .owner
                .folder
                .join(format!("received-{revision}.deckbridge"));
            if path.exists() {
                ensure!(deck_core::read(&path)? == *bytes, "file conflict");
            } else {
                deck_core::save(&path, None, &deck_core::decode(bytes)?)?;
            }
            self.shared = self.pending.take();
        } else {
            self.pending = None;
        }
        self.proposal =
            Some(json!({"revision":revision,"status":if accept{"accepted"}else{"rejected"}}));
        Ok(())
    }
    pub fn perform(
        &self,
        source: &str,
        id: &str,
        action: &Value,
        execute: impl FnOnce(&Value) -> Result<(), (u16, &'static str)>,
    ) -> Result<Reply> {
        if id.len() != 36 || !action.is_object() {
            return Ok(error(400, "invalid_request"));
        }
        let Ok(key) = Uuid::parse_str(id) else {
            return Ok(error(400, "invalid_id"));
        };
        let key = key.to_string();
        let hash = action_hash(action)?;
        // SQLite autocommit makes an interrupted dispatch permanently uncertain.
        let inserted = self.db.execute(
            "INSERT OR IGNORE INTO receipts VALUES(?,?,?,NULL,NULL)",
            params![source, key, hash],
        )?;
        let (status, message) = if inserted == 1 {
            let (status, message) = match execute(action) {
                Ok(()) => (200, None),
                Err((code, err)) => (code, Some(err.to_owned())),
            };
            self.db.execute(
                "UPDATE receipts SET status=?,error=? WHERE source=? AND id=?",
                params![status, message, source, key],
            )?;
            (status, message)
        } else {
            let (prior, status, err): (Vec<u8>, Option<u16>, Option<String>) = self.db.query_row(
                "SELECT request,status,error FROM receipts WHERE source=? AND id=?",
                params![source, key],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )?;
            if prior != hash {
                (409, Some("id_conflict".into()))
            } else if let Some(code) = status {
                (code, err)
            } else {
                (409, Some("outcome_unknown".into()))
            }
        };
        let mut result = json!({"id":id,"ok":status==200});
        if let Some(err) = message {
            result["error"] = err.into();
        }
        Ok((status, result))
    }
}

#[test]
fn old_state_is_not_adopted_or_modified() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let original = dir.path().join("paired_device.json");
    std::fs::write(&original, b"original")?;
    assert!(Owner::acquire(dir.path()).is_err());
    assert_eq!(std::fs::read(original)?, b"original");
    let v3 = dir.path().join("agent-v3");
    std::fs::create_dir(&v3)?;
    let owner = Owner::acquire(&v3)?;
    assert!(Owner::acquire(&v3).is_err());
    drop(owner);
    Owner::acquire(&v3)?;
    Ok(())
}

#[test]
fn expired_invitation_and_stale_review_do_not_change_the_shared_profile() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut state = State::open(Owner::acquire(dir.path())?, "test".into())?;
    let addr = "127.0.0.1:8768".parse()?;
    let request = |uri: String| {
        json!({"invite":uri.split_once("&invite=").unwrap().1,
               "mobile_device_id":"ci","mobile_display_name":"CI"})
    };
    let expired = request(state.invite(addr)?);
    state.invitation.as_mut().unwrap().1 = Instant::now();
    assert_eq!(state.pair(&expired)?.0, 403);
    let valid = request(state.invite(addr)?);
    assert_eq!(state.pair(&valid)?.0, 200);
    let draft = deck_core::editor::starter("Draft");
    let (code, proposal) = state.propose(&json!({"base_revision":null,"profile":draft}));
    assert_eq!(code, 202);
    assert!(state.review("stale", true).is_err());
    assert!(state.shared.is_none());
    state.publish(Some(&deck_core::editor::starter("Local")))?;
    let current = state.revision();
    assert!(
        state
            .review(proposal["revision"].as_str().unwrap(), true)
            .is_err()
    );
    assert_eq!(state.revision(), current);
    Ok(())
}
