//! Portable Android deck validation and editing. Never dispatches an action.
use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::de::{self, Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    fmt,
    fs::File,
    io::{Cursor, Read, Write},
    path::Path,
};

pub const LIMIT: usize = 1 << 20;
pub mod editor;
const MEDIA: &str =
    "media.vol_up media.vol_down media.mute media.play_pause media.prev_track media.next_track";
const COMBO: &str = "copy paste cut search undo redo show_desktop snipping_overlay vscode_palette vscode_quick_open vscode_sidebar discord_mute discord_deafen discord_switch premiere_cut premiere_export premiere_save";

// serde_json::Value alone keeps the last duplicate; Android and Python reject the file.
struct Unique(Value);
impl<'de> Deserialize<'de> for Unique {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Json;
        impl<'de> Visitor<'de> for Json {
            type Value = Unique;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("JSON with unique keys")
            }
            fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Unique, M::Error> {
                let mut out = serde_json::Map::new();
                while let Some(k) = map.next_key::<String>()? {
                    if out.contains_key(&k) {
                        return Err(de::Error::custom("duplicate field"));
                    }
                    out.insert(k, map.next_value::<Unique>()?.0);
                }
                Ok(Unique(Value::Object(out)))
            }
            fn visit_seq<S: SeqAccess<'de>>(self, mut seq: S) -> Result<Unique, S::Error> {
                let mut out = Vec::new();
                while let Some(item) = seq.next_element::<Unique>()? {
                    out.push(item.0);
                }
                Ok(Unique(Value::Array(out)))
            }
            fn visit_str<E>(self, v: &str) -> Result<Unique, E> {
                Ok(Unique(v.into()))
            }
            fn visit_bool<E>(self, v: bool) -> Result<Unique, E> {
                Ok(Unique(v.into()))
            }
            fn visit_i64<E>(self, v: i64) -> Result<Unique, E> {
                Ok(Unique(v.into()))
            }
            fn visit_u64<E>(self, v: u64) -> Result<Unique, E> {
                Ok(Unique(v.into()))
            }
            fn visit_unit<E>(self) -> Result<Unique, E> {
                Ok(Unique(Value::Null))
            }
        }
        d.deserialize_any(Json)
    }
}

pub fn parse(raw: &[u8]) -> Result<Value> {
    ensure!(raw.len() <= LIMIT + 1024, "oversize JSON");
    Ok(serde_json::from_slice::<Unique>(raw)?.0)
}
pub fn digest(data: &[u8]) -> String {
    format!("{:x}", Sha256::digest(data))
}

fn fields(v: &Value, required: &str, optional: &str) -> Result<()> {
    let obj = v.as_object().context("expected object")?;
    ensure!(
        required.split_whitespace().all(|k| obj.contains_key(k))
            && obj.keys().all(|k| required
                .split_whitespace()
                .chain(optional.split_whitespace())
                .any(|f| f == k)),
        "invalid fields: expected {required}"
    );
    Ok(())
}
fn text(v: &Value, max: usize, empty: bool) -> Result<&str> {
    let s = v.as_str().context("expected string")?;
    ensure!(
        (empty || !s.trim().is_empty()) && s.encode_utf16().count() <= max,
        "invalid text length"
    );
    Ok(s)
}
fn number(v: &Value, low: u64, high: u64) -> Result<u64> {
    v.as_u64()
        .filter(|x| (low..=high).contains(x))
        .context("invalid integer")
}
fn optional_number(v: &Value, key: &str, default: u64, max: u64) -> Result<u64> {
    v.get(key).map_or(Ok(default), |x| number(x, 1, max))
}
pub fn identifier(s: &str) -> bool {
    (1..=64).contains(&s.len())
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
}
pub fn image(s: &str, side: u32) -> Result<Vec<u8>> {
    let data = s
        .strip_prefix("data:image/png;base64,")
        .context("PNG URI required")?;
    ensure!(data.len() <= (LIMIT / 2).div_ceil(3) * 4, "PNG too large");
    let raw = STANDARD.decode(data)?;
    ensure!(raw.len() <= LIMIT / 2, "PNG too large");
    let mut decoder = png::Decoder::new(Cursor::new(&raw));
    decoder.set_limits(png::Limits { bytes: 24 * LIMIT });
    let mut reader = decoder.read_info()?;
    ensure!(
        reader.info().width.max(reader.info().height) <= side,
        "PNG dimensions"
    );
    let len = reader
        .output_buffer_size()
        .filter(|n| *n <= side as usize * side as usize * 8)
        .context("PNG buffer")?;
    reader.next_frame(&mut vec![0; len])?;
    Ok(raw)
}
fn kind(intent: &str) -> Option<&'static str> {
    let id = intent.strip_prefix("deck.intent.")?;
    match id {
        "key.enter" | "key.escape" => Some("key"),
        "page.next" | "page.prev" => Some("page_nav"),
        "noop" => Some("noop"),
        "inject_text" => Some("text"),
        _ if MEDIA.split_whitespace().any(|v| v == id) => Some("media"),
        _ if COMBO.split_whitespace().any(|v| v == id) => Some("combo"),
        _ => None,
    }
}
fn action(v: &Value) -> Result<()> {
    let k = kind(text(&v["intentId"], 100, false)?).context("unknown intent")?;
    ensure!(v["kind"] == k, "intent mismatch");
    if k == "text" {
        fields(&v["payload"], "literal", "")?;
        text(&v["payload"]["literal"], 2000, false)?;
    } else {
        fields(&v["payload"], "", "")?;
    }
    Ok(())
}
fn gestures(v: &Value) -> Result<()> {
    let map = v.as_object().context("invalid gestures")?;
    ensure!(!map.is_empty(), "empty gestures");
    let hold = map.contains_key("press") || map.contains_key("release");
    for (name, steps) in map {
        ensure!(
            if hold {
                matches!(name.as_str(), "press" | "release")
            } else {
                matches!(name.as_str(), "tap" | "alternate" | "long" | "double")
            },
            "gesture conflict"
        );
        let steps = steps.as_array().context("invalid steps")?;
        ensure!((1..=8).contains(&steps.len()), "step count");
        let (mut calls, mut ms) = (0, 0);
        for step in steps {
            let repeat = optional_number(step, "repeat", 1, 4)?;
            calls += repeat;
            ms += number(&step["waitMs"], 0, 5000)? * repeat;
            ensure!(calls <= 8 && ms <= 15000, "sequence limit");
            if let Some(cond) = step.get("condition") {
                ensure!(
                    matches!(
                        cond.as_str(),
                        Some("playing" | "paused" | "muted" | "unmuted")
                    ),
                    "condition"
                );
            }
            let required = match text(&step["intentId"], 100, false)? {
                "studio.app_launch" => {
                    ensure!(identifier(text(&step["app_id"], 64, false)?), "app ID");
                    "intentId waitMs app_id"
                }
                "studio.obs_hotkey" => {
                    ensure!(identifier(text(&step["id"], 64, false)?), "hotkey");
                    "intentId waitMs id"
                }
                "studio.volume_set" => {
                    number(&step["volume"], 0, 100)?;
                    "intentId waitMs volume"
                }
                id => {
                    ensure!(
                        matches!(kind(id), Some("media" | "key" | "combo")),
                        "step intent"
                    );
                    "intentId waitMs"
                }
            };
            fields(step, required, "repeat condition")?;
        }
    }
    Ok(())
}
fn control(v: &Value, i: usize, knob: bool) -> Result<&str> {
    if knob {
        fields(
            v,
            "id sortIndex label subtitle enabled visible rotateCcw rotateCw press",
            "iconToken",
        )?;
        ensure!(
            v["id"] == ["knob_top", "knob_middle", "knob_bottom"][i],
            "knob order"
        );
        for key in ["rotateCcw", "rotateCw", "press"] {
            fields(&v[key], "kind intentId payload", "")?;
            action(&v[key])?;
        }
    } else {
        fields(
            v,
            "id sortIndex label subtitle enabled visible kind intentId payload",
            "iconToken color activeColor toggle gestures folderPageId",
        )?;
        action(v)?;
        for key in ["color", "activeColor"] {
            if let Some(color) = v.get(key) {
                let c = text(color, 7, false)?;
                ensure!(
                    c.len() == 7
                        && c.starts_with('#')
                        && c[1..].bytes().all(|x| x.is_ascii_hexdigit()),
                    "color"
                );
            }
        }
        if let Some(g) = v.get("gestures") {
            gestures(g)?;
        }
        let toggle = v
            .get("toggle")
            .map_or(Some(false), Value::as_bool)
            .context("toggle")?;
        ensure!(
            toggle == v["gestures"].get("alternate").is_some()
                && (!toggle || v["gestures"].get("tap").is_some()),
            "toggle actions"
        );
    }
    let id = text(&v["id"], 64, false)?;
    ensure!(
        identifier(id) && !id.starts_with("audio_") && v["sortIndex"].as_u64() == Some(i as u64),
        "ID or order"
    );
    ensure!(
        v["visible"].is_boolean() && v["enabled"].is_boolean(),
        "control flags"
    );
    text(&v["label"], 100, v["kind"] == "noop")?;
    text(&v["subtitle"], 200, true)?;
    if let Some(icon) = v.get("iconToken") {
        let icon = text(icon, LIMIT, false)?;
        if !identifier(icon) {
            ensure!(!knob, "knob icon");
            image(icon, 256)?;
        }
    }
    Ok(id)
}
pub fn encode(v: &Value) -> Result<Vec<u8>> {
    fields(v, "format version name deck", "")?;
    ensure!(
        v["format"] == "deckbridge" && v["version"] == 1,
        "format or version"
    );
    let name = text(&v["name"], 64, false)?;
    let d = &v["deck"];
    fields(
        d,
        "schemaVersion activePageIndex pages knobs",
        "profileName style",
    )?;
    ensure!(
        d["schemaVersion"] == 4 && d.get("profileName").is_none_or(|n| n == name),
        "deck metadata"
    );
    if let Some(style) = d.get("style") {
        fields(style, "theme backdrop textSize immersive", "image")?;
        ensure!(
            matches!(
                style["theme"].as_str(),
                Some("OBSIDIAN" | "TITANIUM" | "MIDNIGHT")
            ) && matches!(
                style["backdrop"].as_str(),
                Some("GRID" | "GRADIENT" | "IMAGE" | "ANIMATED")
            ) && style["immersive"].is_boolean(),
            "style"
        );
        number(&style["textSize"], 10, 24)?;
        if style.get("image").is_some() || style["backdrop"] == "IMAGE" {
            image(text(&style["image"], LIMIT, false)?, 1280)?;
        }
    }
    let pages = d["pages"].as_array().context("pages")?;
    ensure!((1..=10).contains(&pages.len()), "page count");
    number(&d["activePageIndex"], 0, pages.len() as u64 - 1)?;
    let mut ids = HashSet::new();
    let mut locations = HashMap::new();
    let mut anchors = Vec::new();
    for (page, p) in pages.iter().enumerate() {
        fields(p, "buttons", "columns rows name")?;
        if let Some(n) = p.get("name") {
            text(n, 64, false)?;
        }
        let slots = optional_number(p, "columns", 3, 6)? * optional_number(p, "rows", 3, 6)?;
        let buttons = p["buttons"].as_array().context("buttons")?;
        ensure!(buttons.len() == slots as usize, "grid size");
        for (i, b) in buttons.iter().enumerate() {
            let id = control(b, i, false)?;
            ensure!(ids.insert(id), "duplicate ID");
            locations.insert(id, page);
            if let Some(anchor) = b.get("folderPageId") {
                ensure!(b.get("gestures").is_none(), "folder gesture");
                anchors.push((page, text(anchor, 64, false)?));
            }
        }
    }
    for (page, target) in anchors {
        ensure!(
            locations.get(target).is_some_and(|p| *p != page),
            "folder target"
        );
    }
    let knobs = d["knobs"].as_array().context("knobs")?;
    ensure!(knobs.len() == 3, "knob count");
    for (i, k) in knobs.iter().enumerate() {
        ensure!(ids.insert(control(k, i, true)?), "duplicate ID");
    }
    let bytes = serde_json::to_vec(v)?;
    ensure!(bytes.len() <= LIMIT, "profile too large");
    Ok(bytes)
}
pub fn decode(raw: &[u8]) -> Result<Value> {
    ensure!(raw.len() <= LIMIT, "profile too large");
    let v = parse(raw)?;
    encode(&v)?;
    Ok(v)
}
pub fn read(path: &Path) -> Result<Vec<u8>> {
    let mut raw = Vec::new();
    File::open(path)?
        .take((LIMIT + 1) as u64)
        .read_to_end(&mut raw)?;
    ensure!(raw.len() <= LIMIT, "profile too large");
    Ok(raw)
}
pub fn save(path: &Path, expected: Option<&str>, value: &Value) -> Result<String> {
    let raw = encode(value)?;
    let mut tmp = tempfile::NamedTempFile::new_in(path.parent().context("missing parent")?)?;
    tmp.write_all(&raw)?;
    tmp.as_file().sync_all()?;
    if let Some(rev) = expected {
        if digest(&read(path)?) != rev {
            bail!("file changed on disk");
        }
        tmp.persist(path)?;
    } else {
        tmp.persist_noclobber(path)?;
    }
    Ok(digest(&raw))
}
