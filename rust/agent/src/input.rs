//! Only named shortcuts and media controls; arbitrary chords and text are not a permission.
use enigo::{Direction, Enigo, Key, Keyboard, Settings};
use serde_json::Value;

type Denial = (u16, &'static str);
const DENIED: Denial = (403, "not_allowed");
const FAILED: Denial = (500, "execution_failed");

pub fn allowed() -> bool {
    #[cfg(target_os = "macos")]
    {
        #[link(name = "ApplicationServices", kind = "framework")]
        unsafe extern "C" {
            fn AXIsProcessTrusted() -> bool;
        }
        // Observe existing consent only; never request or modify it here.
        unsafe { AXIsProcessTrusted() }
    }
    #[cfg(not(target_os = "macos"))]
    {
        cfg!(windows)
    }
}
fn key(name: &str) -> Option<Key> {
    match name {
        "ctrl" | "control" => Some(Key::Control),
        "cmd" | "win" | "super" => Some(Key::Meta),
        "alt" => Some(Key::Alt),
        "shift" => Some(Key::Shift),
        "up" => Some(Key::UpArrow),
        "down" => Some(Key::DownArrow),
        "left" => Some(Key::LeftArrow),
        "right" => Some(Key::RightArrow),
        "enter" | "return" => Some(Key::Return),
        "esc" | "escape" => Some(Key::Escape),
        "tab" => Some(Key::Tab),
        "space" => Some(Key::Space),
        "delete" => Some(Key::Delete),
        "backspace" => Some(Key::Backspace),
        _ if name.len() == 1 && name.as_bytes()[0].is_ascii_alphanumeric() => {
            Some(Key::Unicode(name.as_bytes()[0] as char))
        }
        _ => None,
    }
}
fn shortcut(keys: &[&str]) -> bool {
    let modifier = if cfg!(windows) { "ctrl" } else { "cmd" };
    matches!(keys,[m,"c"|"v"|"x"|"f"|"z"|"p"|"b"|"k"|"m"|"s"]|[m,"shift","p"|"m"|"d"] if *m==modifier)
        || if cfg!(windows) {
            matches!(keys, ["ctrl", "y"] | ["win", "d"] | ["win", "shift", "s"])
        } else {
            matches!(keys, ["cmd", "shift", "z" | "4"] | ["ctrl", "up"])
        }
}
fn plan(policy: &Value, action: &Value) -> Result<Vec<Key>, Denial> {
    let kind = action["type"].as_str().ok_or(DENIED)?;
    if !action.as_object().is_some_and(|m| m.len() == 2) {
        return Err(DENIED);
    }
    if kind == "media" && policy["media"] == true {
        return Ok(vec![match action["action"].as_str().ok_or(DENIED)? {
            "vol_down" => Key::VolumeDown,
            "vol_up" => Key::VolumeUp,
            "mute" => Key::VolumeMute,
            "play_pause" => Key::MediaPlayPause,
            "next_track" => Key::MediaNextTrack,
            "prev_track" => Key::MediaPrevTrack,
            _ => return Err(DENIED),
        }]);
    }
    if policy["shortcuts"] != true {
        return Err(DENIED);
    }
    if kind == "key" {
        let name = action["key"].as_str().ok_or(DENIED)?;
        if !matches!(name, "enter" | "escape") {
            return Err(DENIED);
        }
        return Ok(vec![key(name).ok_or(DENIED)?]);
    }
    let keys = match kind {
        "combo" => &action["keys"],
        "obs_hotkey" => &policy["obs_hotkeys"][action["id"].as_str().ok_or(DENIED)?]["keys"],
        _ => return Err(DENIED),
    };
    let names: Vec<_> = keys
        .as_array()
        .ok_or(DENIED)?
        .iter()
        .map(|k| k.as_str().ok_or(DENIED))
        .collect::<Result<_, _>>()?;
    if names.is_empty() || names.len() > 8 || (kind == "combo" && !shortcut(&names)) {
        return Err(DENIED);
    }
    names.into_iter().map(|s| key(s).ok_or(DENIED)).collect()
}

fn send(
    keys: &[Key],
    mut event: impl FnMut(Key, Direction) -> Result<(), Denial>,
) -> Result<(), Denial> {
    let mut pressed = Vec::new();
    let mut outcome = Ok(());
    for &k in keys {
        if let Err(err) = event(k, Direction::Press) {
            outcome = Err(err);
            break;
        }
        pressed.push(k);
    }
    for k in pressed.into_iter().rev() {
        if let Err(err) = event(k, Direction::Release) {
            outcome = Err(err);
        }
    }
    outcome
}

pub fn dispatch(policy: &Value, action: &Value) -> Result<(), Denial> {
    let keys = plan(policy, action)?;
    if !allowed() {
        return Err(DENIED);
    }
    let mut input = Enigo::new(&Settings {
        open_prompt_to_get_permissions: false,
        ..Settings::default()
    })
    .map_err(|_| DENIED)?;
    send(&keys, |k, d| input.key(k, d).map_err(|_| FAILED))
}

#[test]
fn input_requires_local_consent_and_releases_on_failure() {
    use serde_json::json;
    let modifier = if cfg!(windows) { "ctrl" } else { "cmd" };
    let action = json!({"type":"combo","keys":[modifier,"shift","p"]});
    let policy = json!({"shortcuts":true});
    assert!(plan(&json!({}), &action).is_err());
    assert!(plan(&policy, &json!({"type":"combo","keys":["win","r"]})).is_err());
    assert!(plan(&policy, &json!({"type":"media","action":"mute"})).is_err());
    let keys = plan(&policy, &action).unwrap();
    let mut events = Vec::new();
    let result = send(&keys, |k, d| {
        events.push((k, d));
        if events.len() == 3 {
            Err(FAILED)
        } else {
            Ok(())
        }
    });
    assert!(result.is_err());
    assert_eq!(
        events[3..],
        [(keys[1], Direction::Release), (keys[0], Direction::Release)]
    );
    assert_eq!(
        plan(
            &json!({"media":true}),
            &json!({"type":"media","action":"play_pause"})
        )
        .unwrap(),
        [Key::MediaPlayPause]
    );
}
