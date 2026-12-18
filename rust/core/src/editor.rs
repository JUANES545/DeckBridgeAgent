use crate::{decode, digest, encode, read, save};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

pub fn starter(name: &str) -> Value {
    let media = |key: &str| json!({"kind":"media","intentId":format!("deck.intent.media.{key}"),"payload":{}});
    let buttons:Vec<_>=[("Previous","prev_track"),("Play / Pause","play_pause"),("Next","next_track"),
        ("Quieter","vol_down"),("Mute","mute"),("Louder","vol_up")].into_iter().enumerate().map(|(i,(label,key))|{
        let mut v=json!({"id":format!("media_{i}"),"sortIndex":i,"label":label,"subtitle":"","enabled":true,"visible":true});
        for (k,value) in media(key).as_object().unwrap(){v[k]=value.clone();}
        v
    }).collect();
    let knobs:Vec<_>=[("top","Volume","vol_down","vol_up","mute"),("middle","Track","prev_track","next_track","play_pause"),
        ("bottom","Playback","vol_down","vol_up","play_pause")].into_iter().enumerate().map(|(i,(id,label,ccw,cw,press))|
        json!({"id":format!("knob_{id}"),"sortIndex":i,"label":label,"subtitle":"","enabled":true,"visible":true,
            "rotateCcw":media(ccw),"rotateCw":media(cw),"press":media(press)})).collect();
    json!({"format":"deckbridge","version":1,"name":name,"deck":{"schemaVersion":4,"activePageIndex":0,
        "profileName":name,"style":{"theme":"OBSIDIAN","backdrop":"GRID","textSize":14,"immersive":false},
        "pages":[{"name":"Media","columns":3,"rows":2,"buttons":buttons}],"knobs":knobs}})
}

pub struct Editor {
    profile: Value,
    undo: Vec<Value>,
    file: Option<(PathBuf, String)>,
    saved: String,
}
impl Editor {
    pub fn new(profile: Value) -> Result<Self> {
        let saved = digest(&encode(&profile)?);
        Ok(Self {
            profile,
            undo: Vec::new(),
            file: None,
            saved,
        })
    }
    pub fn open(path: &Path) -> Result<Self> {
        let raw = read(path)?;
        let mut state = Self::new(decode(&raw)?)?;
        state.file = Some((path.into(), digest(&raw)));
        Ok(state)
    }
    pub fn profile(&self) -> &Value {
        &self.profile
    }
    pub fn path(&self) -> Option<&Path> {
        self.file.as_ref().map(|f| f.0.as_path())
    }
    pub fn dirty(&self) -> bool {
        digest(&serde_json::to_vec(&self.profile).unwrap()) != self.saved
    }
    pub fn apply(&mut self, profile: Value) -> Result<()> {
        encode(&profile)?;
        if profile != self.profile {
            if self.undo.len() == 20 {
                self.undo.remove(0);
            }
            self.undo
                .push(std::mem::replace(&mut self.profile, profile));
        }
        Ok(())
    }
    pub fn reorder(&mut self, page: usize, from: usize, to: usize) -> Result<()> {
        let mut next = self.profile.clone();
        let items = next["deck"]["pages"][page]["buttons"]
            .as_array_mut()
            .context("page")?;
        ensure!(from < items.len() && to < items.len(), "grid boundary");
        items.swap(from, to);
        items[from]["sortIndex"] = from.into();
        items[to]["sortIndex"] = to.into();
        self.apply(next)
    }
    pub fn undo(&mut self) -> Result<()> {
        self.profile = self.undo.pop().context("nothing to undo")?;
        Ok(())
    }
    pub fn store(&mut self, path: &Path) -> Result<()> {
        ensure!(
            path.extension().and_then(|x| x.to_str()) == Some("deckbridge"),
            "expected .deckbridge"
        );
        let expected = self
            .file
            .as_ref()
            .filter(|x| x.0 == path)
            .map(|x| x.1.as_str());
        let hash = save(path, expected, &self.profile)?;
        self.saved = hash.clone();
        self.file = Some((path.into(), hash));
        Ok(())
    }
}

#[test]
fn edit_reorder_undo_save_conflict() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("example.deckbridge");
    let mut editor = Editor::new(starter("Trabajo 🎛"))?;
    editor.reorder(0, 0, 1)?;
    assert_eq!(
        editor.profile()["deck"]["pages"][0]["buttons"][1]["id"],
        "media_0"
    );
    editor.undo()?;
    assert!(!editor.dirty());
    editor.store(&path)?;
    let mut other = Editor::open(&path)?;
    editor.reorder(0, 0, 2)?;
    editor.store(&path)?;
    assert!(other.store(&path).is_err());
    assert_eq!(Editor::open(&path)?.profile(), editor.profile());
    assert!(Editor::new(starter("New"))?.store(&path).is_err());
    Ok(())
}
