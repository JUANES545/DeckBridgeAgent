use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use windows::{
    Win32::{
        Foundation::CloseHandle,
        Media::Audio::*,
        System::{Com::*, Threading::*},
        UI::WindowsAndMessaging::*,
    },
    core::{Interface, PWSTR},
};

fn basename(pid: u32) -> Result<String> {
    let mut buf = [0u16; 32768];
    let mut size = buf.len() as u32;
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid)?;
        let result = QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut size,
        );
        CloseHandle(handle)?;
        result?;
    }
    let path = String::from_utf16(&buf[..size as usize])?;
    Ok(std::path::Path::new(&path)
        .file_name()
        .context("process name")?
        .to_string_lossy()
        .to_lowercase())
}

pub fn foreground() -> Result<String> {
    let mut pid = 0;
    unsafe {
        GetWindowThreadProcessId(GetForegroundWindow(), Some(&mut pid));
    }
    basename(pid)
}
pub fn playback() -> Result<Value> {
    use windows::Media::Control::{
        GlobalSystemMediaTransportControlsSessionManager as Manager,
        GlobalSystemMediaTransportControlsSessionPlaybackStatus as Status,
    };
    let manager = Manager::RequestAsync()?.join()?;
    let status = manager
        .GetCurrentSession()?
        .GetPlaybackInfo()?
        .PlaybackStatus()?;
    Ok(match status {
        Status::Playing => "playing".into(),
        Status::Paused => "paused".into(),
        Status::Stopped => "stopped".into(),
        _ => Value::Null,
    })
}

pub fn sessions(device: &IMMDevice, action: &Value) -> Result<Value> {
    let write = action["type"] == "mixer_set";
    let mut out = Vec::new();
    // All COM interfaces are confined to the helper's initialized thread.
    unsafe {
        let manager: IAudioSessionManager2 = device.Activate(CLSCTX_ALL, None)?;
        let entries = manager.GetSessionEnumerator()?;
        for i in 0..entries.GetCount()? {
            let session: IAudioSessionControl2 = entries.GetSession(i)?.cast()?;
            let Ok(label) = basename(session.GetProcessId()?) else {
                continue;
            };
            let raw = session.GetSessionInstanceIdentifier()?;
            let id = raw.to_string();
            CoTaskMemFree(Some(raw.0.cast()));
            let id = deck_core::digest(id?.as_bytes());
            let level: ISimpleAudioVolume = session.cast()?;
            if write {
                if action["id"] != id {
                    continue;
                }
                if let Some(n) = action["volume"].as_u64().filter(|n| *n <= 100) {
                    level.SetMasterVolume(n as f32 / 100.0, std::ptr::null())?;
                    ensure!(
                        (level.GetMasterVolume()? * 100.0 - n as f32).abs() <= 1.0,
                        "level mismatch"
                    );
                } else {
                    let muted = action["muted"].as_bool().context("mute flag")?;
                    level.SetMute(muted, std::ptr::null())?;
                    ensure!(level.GetMute()?.as_bool() == muted, "mute mismatch");
                }
                return Ok(json!({"ok":true}));
            }
            out.push(json!({"id":id,"label":label,"volume":(level.GetMasterVolume()?*100.0).round() as u32,"muted":level.GetMute()?.as_bool()}));
        }
    }
    if write {
        bail!("session expired");
    }
    Ok(Value::Array(out))
}
