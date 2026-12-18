use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
#[cfg(target_os = "macos")]
mod mac_outputs;
use std::{
    io::{Read, Write},
    net::{SocketAddr, TcpStream},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::Duration,
};

pub fn catalog(folder: &Path) -> Result<Value> {
    let path = folder.join("catalog.json");
    if !path.try_exists()? {
        return Ok(json!({}));
    }
    ensure!(!path.is_symlink(), "catalog link");
    let v = deck_core::parse(&deck_core::read(&path)?)?;
    let obj = v.as_object().context("catalog object")?;
    for (key, value) in obj {
        match key.as_str() {
            "mcp" | "apps" | "obs_hotkeys" => ensure!(
                value.as_object().is_some_and(|entries| entries
                    .iter()
                    .all(|(id, item)| deck_core::identifier(id) && item.is_object())),
                "invalid entries"
            ),
            "active_app" | "mixer" | "audio" => ensure!(value.is_boolean(), "invalid opt-in"),
            "obs" => ensure!(
                value["scenes"]
                    .as_array()
                    .is_some_and(|scenes| scenes.iter().all(Value::is_string)),
                "invalid OBS catalog"
            ),
            _ => bail!("unknown permission"),
        }
    }
    Ok(v)
}

fn target(app: &Value) -> Result<PathBuf> {
    let path = Path::new(app["path"].as_str().context("application path")?);
    ensure!(
        path.is_absolute() && !path.is_symlink() && !path.to_string_lossy().starts_with("\\\\"),
        "local path required"
    );
    let path = path.canonicalize()?;
    let ext = path.extension().and_then(|s| s.to_str()).unwrap_or("");
    if cfg!(windows) {
        ensure!(
            path.is_file()
                && ext.eq_ignore_ascii_case("exe")
                && !path.to_string_lossy().starts_with(r"\\?\UNC\"),
            "expected Windows application"
        );
    } else {
        ensure!(path.is_dir() && ext == "app", "expected application bundle");
    }
    Ok(path)
}

fn obs(config: &Value, scene: Option<&str>) -> Result<Value> {
    obs_authenticated(config, scene, std::env::var("DECKBRIDGE_OBS_PASSWORD")?)
}

fn obs_authenticated(config: &Value, scene: Option<&str>, password: String) -> Result<Value> {
    let allowed = config["scenes"].as_array().context("scenes")?;
    ensure!(
        scene.is_none_or(|s| allowed.iter().any(|x| x == s)),
        "scene not allowed"
    );
    ensure!(!password.is_empty(), "OBS credentials missing");
    let port = u16::try_from(
        config
            .get("port")
            .map_or(Some(4455), Value::as_u64)
            .context("port")?,
    )?;
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let timeout = Duration::from_millis(1000);
    let stream = TcpStream::connect_timeout(&addr, timeout)?;
    stream.set_read_timeout(Some(timeout))?;
    stream.set_write_timeout(Some(timeout))?;
    let (mut ws, _) = tungstenite::client(format!("ws://{addr}"), stream)
        .map_err(|_| anyhow::anyhow!("OBS connection"))?;
    let hello: Value = serde_json::from_str(ws.read()?.to_text()?)?;
    ensure!(hello["op"] == 0, "OBS handshake");
    let auth = &hello["d"]["authentication"];
    let hash = |s: String| STANDARD.encode(Sha256::digest(s.as_bytes()));
    let proof = hash(
        hash(password + auth["salt"].as_str().context("salt")?)
            + auth["challenge"].as_str().context("challenge")?,
    );
    ws.send(tungstenite::Message::text(
        json!({"op":1,"d":{"rpcVersion":1,"eventSubscriptions":0,"authentication":proof}})
            .to_string(),
    ))?;
    let identified: Value = serde_json::from_str(ws.read()?.to_text()?)?;
    ensure!(identified["op"] == 2, "OBS authentication");
    let mut call = |name: &str, args: Value| -> Result<Value> {
        let id = uuid::Uuid::new_v4().to_string();
        ws.send(tungstenite::Message::text(
            json!({"op":6,"d":{"requestType":name,"requestId":id,"requestData":args}}).to_string(),
        ))?;
        let reply: Value = serde_json::from_str(ws.read()?.to_text()?)?;
        let data = &reply["d"];
        ensure!(
            reply["op"] == 7 && data["requestId"] == id && data["requestStatus"]["result"] == true,
            "OBS request"
        );
        Ok(data["responseData"].clone())
    };
    if let Some(scene) = scene {
        call("SetCurrentProgramScene", json!({"sceneName":scene}))?;
        ensure!(
            call("GetCurrentProgramScene", json!({}))?["currentProgramSceneName"] == scene,
            "scene not applied"
        );
        return Ok(Value::Null);
    }
    let list = call("GetSceneList", json!({}))?;
    let active = &list["currentProgramSceneName"];
    let names: Vec<_> = list["scenes"]
        .as_array()
        .context("scenes")?
        .iter()
        .map(|s| &s["sceneName"])
        .filter(|s| allowed.contains(s))
        .collect();
    Ok(
        json!({"connected":true,"scene":allowed.contains(active).then_some(active),"scenes":names,
        "recording":call("GetRecordStatus",json!({}))?["outputActive"],"streaming":call("GetStreamStatus",json!({}))?["outputActive"]}),
    )
}

pub fn native_audio(action: &Value) -> Result<Value> {
    let level = match action["type"].as_str() {
        Some("volume_set") => Some(
            action["volume"]
                .as_u64()
                .filter(|v| *v <= 100)
                .context("volume")? as u8,
        ),
        Some("status" | "mixer_set") => None,
        _ => bail!("unsupported operation"),
    };
    #[cfg(windows)]
    {
        use windows::Win32::{
            Media::Audio::{Endpoints::IAudioEndpointVolume, *},
            System::Com::*,
        };
        // A short-lived isolated process owns this apartment and all its interfaces.
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
            let result = (|| -> Result<Value> {
                let devices: IMMDeviceEnumerator =
                    CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
                let device = devices.GetDefaultAudioEndpoint(eRender, eMultimedia)?;
                if action["type"] == "mixer_set" || action["mixer"] == true {
                    return windows_sensors::sessions(&device, action);
                }
                let volume: IAudioEndpointVolume = device.Activate(CLSCTX_ALL, None)?;
                if let Some(n) = level {
                    volume.SetMasterVolumeLevelScalar(n as f32 / 100.0, std::ptr::null())?;
                }
                Ok(
                    json!({"volume":(volume.GetMasterVolumeLevelScalar()?*100.0).round() as u32,"muted":volume.GetMute()?.as_bool()}),
                )
            })();
            CoUninitialize();
            result
        }
    }
    #[cfg(target_os = "macos")]
    {
        ensure!(action["type"] != "mixer_set", "Windows only");
        let mut cmd = Command::new("/usr/bin/osascript");
        if let Some(n) = level {
            cmd.arg("-e").arg(format!("set volume output volume {n}"));
        }
        let out = cmd
            .args([
                "-e",
                "set v to get volume settings",
                "-e",
                "return (output volume of v as text) & \":\" & (output muted of v as text)",
            ])
            .output()?;
        ensure!(out.status.success(), "audio unavailable");
        let (n, mute) = std::str::from_utf8(&out.stdout)?
            .trim()
            .split_once(':')
            .context("output")?;
        Ok(json!({"volume":n.parse::<u8>()?,"muted":mute.parse::<bool>()?}))
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = level;
        bail!("unsupported OS")
    }
}

#[cfg(windows)]
mod windows_sensors;

pub fn sensor(action: &Value) -> Result<Value> {
    #[cfg(target_os = "macos")]
    if action["type"] == "audio_output_select" {
        return mac_outputs::outputs(Some(action["uid"].as_str().context("missing output UID")?));
    } else if action["type"] == "status" && action["outputs"] == true {
        return mac_outputs::outputs(None);
    }
    #[cfg(windows)]
    if action["type"] == "status" && action["playback"] == true {
        return windows_sensors::playback();
    }
    native_audio(action)
}

pub(crate) fn audio(action: &Value) -> Result<Value> {
    let mut exe = std::env::current_exe()?;
    exe.set_file_name(if cfg!(windows) {
        "deck-audio.exe"
    } else {
        "deck-audio"
    });
    let mut cmd = Command::new(exe);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }
    let mut child = cmd
        .env_remove("DECKBRIDGE_OBS_PASSWORD")
        .stdout(Stdio::piped())
        .stdin(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let mut input = child.stdin.take().context("audio input")?;
    let bytes = serde_json::to_vec(action)?;
    let writer = thread::spawn(move || input.write_all(&bytes));
    let mut output = child.stdout.take().context("audio pipe")?;
    let reader = thread::spawn(move || {
        let mut raw = Vec::new();
        (&mut output).take(65536).read_to_end(&mut raw)?;
        Ok::<_, std::io::Error>(raw)
    });
    for _ in 0..100 {
        if let Some(exit) = child.try_wait()? {
            ensure!(exit.success(), "audio unavailable");
            writer
                .join()
                .map_err(|_| anyhow::anyhow!("sensor input"))??;
            let raw = reader
                .join()
                .map_err(|_| anyhow::anyhow!("sensor output"))??;
            return deck_core::parse(&raw);
        }
        thread::sleep(Duration::from_millis(20));
    }
    child.kill()?;
    child.wait()?;
    bail!("audio timeout")
}

pub fn status(policy: &Value) -> Value {
    let mut caps = vec!["test_echo"];
    let mut hotkeys = Vec::new();
    if crate::input::allowed() {
        if policy["media"] == true {
            caps.push("media");
        }
        if policy["shortcuts"] == true {
            caps.extend(["combo", "key"]);
            if let Some(entries) = policy["obs_hotkeys"].as_object() {
                for (id, entry) in entries {
                    if entry["label"].is_string() && entry["keys"].is_array() {
                        hotkeys.push(json!({"id":id,"label":entry["label"]}));
                    }
                }
                if !hotkeys.is_empty() {
                    caps.push("obs_hotkey");
                }
            }
        }
    }
    let mut apps = Vec::new();
    if let Some(entries) = policy["apps"].as_object() {
        for (id, entry) in entries {
            if entry["label"].is_string() && target(entry).is_ok() {
                apps.push(json!({"id":id,"label":entry["label"]}));
            }
        }
    }
    if !apps.is_empty() {
        caps.push("app_launch");
    }
    let levels = if policy["audio"] == true {
        audio(&json!({"type":"status"})).ok()
    } else {
        None
    };
    if levels.is_some() {
        caps.push("volume_set");
    }
    let obs=policy.get("obs").map(|config|obs(config,None).unwrap_or_else(|_|json!({"connected":false,"scene":null,"scenes":[],"recording":null,"streaming":null})));
    if obs
        .as_ref()
        .is_some_and(|v| v["scenes"].as_array().is_some_and(|a| !a.is_empty()))
    {
        caps.push("obs_scene");
    }
    let levels = levels.unwrap_or(Value::Null);
    let channels = if cfg!(windows) && policy["mixer"] == true {
        audio(&json!({"type":"status","mixer":true})).unwrap_or_else(|_| json!([]))
    } else {
        json!([])
    };
    if channels.as_array().is_some_and(|v| !v.is_empty()) {
        caps.push("mixer_set");
    }
    let playback = if cfg!(windows) && policy["audio"] == true {
        audio(&json!({"type":"status","playback":true})).unwrap_or(Value::Null)
    } else {
        Value::Null
    };
    if playback.is_string() {
        caps.push("playback");
    }
    let active = if policy["active_app"] == true {
        caps.push("active_app");
        foreground().ok()
    } else {
        None
    };
    let outputs = if cfg!(target_os = "macos") && policy["audio"] == true {
        audio(&json!({"type":"status","outputs":true})).unwrap_or_else(|_| json!([]))
    } else {
        json!([])
    };
    if outputs.as_array().is_some_and(|o| !o.is_empty()) {
        caps.push("audio_output_select");
    }
    json!({"agent_os":if cfg!(windows){"windows"}else{"darwin"},"capabilities":caps,"apps":apps,"obs":obs,
        "audio_outputs":outputs,
        "volume":levels["volume"],"muted":levels["muted"],"active_app":active,"playback":playback,"obs_hotkeys":hotkeys,"mixer":channels})
}

fn foreground() -> Result<String> {
    #[cfg(windows)]
    {
        windows_sensors::foreground()
    }
    #[cfg(target_os = "macos")]
    {
        use objc2_app_kit::NSWorkspace;
        let app = NSWorkspace::sharedWorkspace()
            .frontmostApplication()
            .context("no app")?;
        Ok(app.bundleIdentifier().context("no ID")?.to_string())
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        bail!("unsupported OS")
    }
}

pub fn dispatch(policy: &Value, action: &Value) -> Result<(), (u16, &'static str)> {
    let denied = (403, "not_allowed");
    let failed = (500, "execution_failed");
    let exact = |key: &str| {
        action
            .as_object()
            .is_some_and(|o| o.len() == 2 && o.contains_key(key))
    };
    match action["type"].as_str() {
        Some("audio_output_select")
            if cfg!(target_os = "macos") && policy["audio"] == true && exact("uid") =>
        {
            if !action["uid"]
                .as_str()
                .is_some_and(|s| !s.is_empty() && s.len() <= 512)
            {
                return Err((400, "invalid_action"));
            }
            audio(action).map(|_| ()).map_err(|_| failed)
        }
        Some("combo" | "key" | "media" | "obs_hotkey") => crate::input::dispatch(policy, action),
        Some("test_echo") => crate::studio::echo(action),
        Some("app_launch") if exact("app_id") => {
            let id = action["app_id"].as_str().ok_or(denied)?;
            let path = target(&policy["apps"][id]).map_err(|_| denied)?;
            let mut cmd = if cfg!(windows) {
                Command::new(path)
            } else {
                let mut cmd = Command::new("/usr/bin/open");
                cmd.arg(path);
                cmd
            };
            let mut process = cmd
                .env_remove("DECKBRIDGE_OBS_PASSWORD")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .map_err(|_| failed)?;
            thread::spawn(move || {
                let _ = process.wait();
            });
            Ok(())
        }
        Some("volume_set") if policy["audio"] == true && exact("volume") => {
            let n = action["volume"]
                .as_u64()
                .filter(|n| *n <= 100)
                .ok_or((400, "invalid_action"))?;
            let actual = audio(action).map_err(|_| failed)?;
            if actual["volume"]
                .as_u64()
                .is_some_and(|v| v.abs_diff(n) <= 1)
            {
                Ok(())
            } else {
                Err(failed)
            }
        }
        Some("mixer_set") if cfg!(windows) && policy["mixer"] == true => {
            let fields = action.as_object().ok_or(denied)?;
            if fields.len() != 3
                || !action["id"]
                    .as_str()
                    .is_some_and(|s| s.len() == 64 && s.bytes().all(|c| c.is_ascii_hexdigit()))
                || !(action["volume"].as_u64().is_some_and(|n| n <= 100)
                    || action["muted"].is_boolean())
            {
                return Err((400, "invalid_action"));
            }
            audio(action).map(|_| ()).map_err(|_| failed)
        }
        Some("obs_scene") if exact("scene") => {
            let scene = action["scene"].as_str().ok_or(denied)?;
            if !policy["obs"]["scenes"]
                .as_array()
                .is_some_and(|s| s.contains(&action["scene"]))
            {
                return Err(denied);
            }
            obs(&policy["obs"], Some(scene))
                .map(|_| ())
                .map_err(|_| failed)
        }
        _ => Err(denied),
    }
}

#[test]
fn obs_fixture_only_reads_permitted_state() -> Result<()> {
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    let config = json!({"port":listener.local_addr()?.port(),"scenes":["Allowed"]});
    let fixture = thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut ws = tungstenite::accept(stream).unwrap();
        ws.send(tungstenite::Message::text(
            json!({"op":0,"d":{"authentication":{"salt":"s","challenge":"c"}}}).to_string(),
        ))
        .unwrap();
        let intro: Value = serde_json::from_str(ws.read().unwrap().to_text().unwrap()).unwrap();
        assert_eq!(intro["op"], 1);
        assert!(intro["d"]["authentication"].is_string());
        ws.send(tungstenite::Message::text(r#"{"op":2,"d":{}}"#))
            .unwrap();
        for name in ["GetSceneList", "GetRecordStatus", "GetStreamStatus"] {
            let req: Value = serde_json::from_str(ws.read().unwrap().to_text().unwrap()).unwrap();
            assert_eq!(req["d"]["requestType"], name);
            let payload = if name == "GetSceneList" {
                json!({"scenes":[{"sceneName":"Allowed"},{"sceneName":"Private"}],"currentProgramSceneName":"Private"})
            } else {
                json!({"outputActive":false})
            };
            let msg = json!({"op":7,"d":{"requestId":req["d"]["requestId"],"requestStatus":{"result":true},"responseData":payload}});
            ws.send(tungstenite::Message::text(msg.to_string()))
                .unwrap();
        }
    });
    assert!(obs_authenticated(&config, Some("Private"), "fixture".into()).is_err());
    let result = obs_authenticated(&config, None, "fixture".into())?;
    fixture.join().unwrap();
    assert_eq!(result["scenes"], json!(["Allowed"]));
    assert!(result["scene"].is_null());
    Ok(())
}
