use anyhow::{Context, Result, bail, ensure};
use deck_agent::state::{Owner, State};
use deck_agent::studio::echo;
use deck_core::{LIMIT, decode, digest, editor::starter, encode, parse, read, save};
use serde_json::{Value, json};
use std::{
    io::{BufRead, Read, Write},
    path::PathBuf,
};

fn tools() -> Value {
    let string = json!({"type":"string"});
    let index = json!({"type":"integer","minimum":0,"default":0});
    let specs = [
        ("desktop_status", json!({}), vec![]),
        ("create_profile", json!({"name":string}), vec!["name"]),
        ("read_profile", json!({}), vec![]),
        (
            "edit_profile",
            json!({"revision":string,"target":{"type":"string","enum":["profile","page","button","knob"]},
            "value":{"type":"object"},"page":index,"index":index}),
            vec!["revision", "target", "value"],
        ),
        (
            "run_authorized",
            json!({"action_id":string,"request_id":string}),
            vec!["action_id", "request_id"],
        ),
    ];
    Value::Array(specs.into_iter().map(|(name,properties,required)|json!({
        "name":name,"inputSchema":{"type":"object","properties":properties,"required":required,"additionalProperties":false}
    })).collect())
}
fn call(db: &State, name: &str, args: &Value) -> Result<Value> {
    let fields = args.as_object().context("expected arguments")?;
    let schema = tools()
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == name)
        .context("unknown tool")?["inputSchema"]
        .clone();
    ensure!(
        fields.keys().all(|k| schema["properties"].get(k).is_some()),
        "unknown parameter"
    );
    let folder = &db.owner.folder;
    let path = folder.join("draft.deckbridge");
    let text = |key: &str| args[key].as_str().context("expected string");
    let index = |key: &str| {
        args.get(key)
            .map_or(Some(0), Value::as_u64)
            .context("expected nonnegative index")
    };
    let (profile, expected) = match name {
        "desktop_status" | "run_authorized" => {
            let catalog = folder.join("catalog.json");
            let policy = if catalog.exists() {
                parse(&read(&catalog)?)?
            } else {
                json!({})
            };
            let entries = policy["mcp"].as_object();
            if name == "desktop_status" {
                let ids: Vec<_> = entries
                    .into_iter()
                    .flatten()
                    .filter(|(_, action)| echo(action).is_ok())
                    .map(|(id, _)| id)
                    .collect();
                return Ok(
                    json!({"agent_os":if cfg!(windows){"windows"}else{"darwin"},"capabilities":["test_echo"],
                    "volume":null,"muted":null,"active_app":null,"playback":null,"apps":[],"obs_hotkeys":[],"mixer":[],"obs":null,"authorized_actions":ids}),
                );
            }
            let id = text("action_id")?;
            let request = text("request_id")?;
            let Some(action) = entries.and_then(|e| e.get(id)) else {
                return Ok(json!({"ok":false,"error":"not_allowed"}));
            };
            return Ok(db.perform("mcp", request, action, echo)?.1);
        }
        "create_profile" => (starter(text("name")?), None),
        "read_profile" | "edit_profile" => {
            let raw = read(&path)?;
            let mut profile = decode(&raw)?;
            let revision = digest(&encode(&profile)?);
            if name == "read_profile" {
                return Ok(json!({"profile":profile,"sha256":revision}));
            }
            ensure!(revision == text("revision")?, "stale revision");
            let page = index("page")?;
            let slot = index("index")?;
            let pointer = match text("target")? {
                "profile" => String::new(),
                "page" => format!("/deck/pages/{page}"),
                "button" => format!("/deck/pages/{page}/buttons/{slot}"),
                "knob" => format!("/deck/knobs/{slot}"),
                _ => bail!("unknown target"),
            };
            *profile.pointer_mut(&pointer).context("unknown control")? = args["value"].clone();
            (profile, Some(digest(&raw)))
        }
        _ => bail!("unknown tool"),
    };
    let hash = save(&path, expected.as_deref(), &profile)?;
    Ok(json!({"name":profile["name"],"sha256":hash,"bytes":encode(&profile)?.len()}))
}
fn handle(db: &State, r: &Value) -> Option<Value> {
    let id = r.get("id")?;
    let params = &r["params"];
    let result = match r["method"].as_str()? {
        "initialize" => json!({"protocolVersion":"2025-06-18","capabilities":{"tools":{}},
            "serverInfo":{"name":"DeckBridge Rust Preview","version":env!("CARGO_PKG_VERSION")}}),
        "ping" => json!({}),
        "tools/list" => json!({"tools":tools()}),
        "tools/call" => {
            let output = call(
                db,
                params["name"].as_str().unwrap_or_default(),
                params.get("arguments").unwrap_or(&json!({})),
            );
            let (text, error) = match output {
                Ok(v) => (v.to_string(), false),
                Err(_) => (
                    "Invalid request, stale revision or unavailable draft".into(),
                    true,
                ),
            };
            json!({"content":[{"type":"text","text":text}],"isError":error})
        }
        _ => {
            return Some(
                json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":"Method not found"}}),
            );
        }
    };
    Some(json!({"jsonrpc":"2.0","id":id,"result":result}))
}
fn main() -> Result<()> {
    let path = PathBuf::from(
        std::env::args_os()
            .nth(1)
            .context("private preview directory required")?,
    );
    let db = State::open(Owner::acquire(&path)?, "local".into())?;
    let mut input = std::io::stdin().lock();
    let mut out = std::io::stdout().lock();
    loop {
        let mut raw = Vec::new();
        if input
            .by_ref()
            .take((LIMIT + 1025) as u64)
            .read_until(b'\n', &mut raw)?
            == 0
        {
            break;
        }
        ensure!(raw.len() <= LIMIT + 1024, "message too large");
        let reply = match parse(&raw) {
            Ok(r) => handle(&db, &r),
            Err(_) => Some(
                json!({"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":"Parse error"}}),
            ),
        };
        if let Some(value) = reply {
            writeln!(out, "{value}")?;
            out.flush()?;
        }
    }
    Ok(())
}
