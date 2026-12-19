# DeckBridge Agent developer guide

[Installation and pairing](README.md) · [Android client](https://github.com/JUANES545/DeckBridge)

## Native desktop (3.x)

Use stable Rust on Windows x64 MSVC or macOS ARM64. Run `cargo build --workspace --release --locked`. The `deckbridge` executable uses `deck-audio` in the same directory. `deck-mcp` is an optional stdio server that requires its own private data directory. See [Studio](STUDIO.md).

The [release workflow](.github/workflows/release.yml) runs the Python compatibility suite, native tests, differential protocol checks, packaged startup and installer checks. `rust/package.py` stages the Rust applications and license notices. Only a matching version tag at the tip of `master` can publish the Windows Setup, macOS disk image and SHA-256 manifest.

## Python reference (2.x)

The commands below document the previous implementation and the test oracle. They do not build the 3.x release.

---

## Quick start

macOS (Python 3.13):

```bash
python3 -m venv .venv
source .venv/bin/activate
python -m pip install -r requirements.txt
python server.py
```

Windows (PowerShell, Python 3.12):

```powershell
py -3.12 -m venv .venv
.\.venv\Scripts\python.exe -m pip install -r requirements.txt
.\.venv\Scripts\python.exe server.py
```

Use port 8765 for the companion window. For a custom LAN endpoint, pass the port as an argument, for example `python server.py 9000`, and update the phone settings.

### Windows pairing test over USB

The `Studio-Windows-Setup` branch artifact includes `preview.sha256` and a per-user setup with no registry entry, shortcuts, launch or login task. Verify the executable's SHA-256 before running it. Pick a **new, empty** installation directory. Start `DeckBridge.exe --desktop-test` from that directory, then choose **Abrir DeckBridge...** from the tray. Close the window with its title-bar button; reopen from the same menu. **Salir** stops the tray, closes the companion and removes the temporary pairing state. The test listener uses `127.0.0.1:18767` only. Actions, firewall changes, UDP and update checks are disabled. It does not replace a running agent or use its state. Remove only the isolated preview folder after exiting. This is not the public installer.

Run `python -X utf8 server.py --loopback-test` in a Windows console. The agent listens only on `127.0.0.1:18765`, uses a fresh temporary pairing directory and skips firewall setup, UDP discovery, desktop menus and update checks. It rejects desktop actions. With USB port forwarding in place, start pairing on the phone, compare the displayed device and code, then enter `a` to approve or `r` to reject. Enter `q` to stop and discard test state.

For normal LAN sessions, `DECKBRIDGE_SKIP_FIREWALL=1` skips firewall setup but does not restrict the listening address. The agent leaves existing block rules in place.

---

## Platform setup

### macOS

Grant **Accessibility** and **Input Monitoring** for Terminal (or the built binary) in System Settings → Privacy & Security.

**Build the application:**
```bash
bash builds/mac/build_mac_app.sh
```

### Windows

The packaged agent can request permission to add firewall rules for TCP 8765 and UDP 8766. Use a trusted private network.

**Build `.exe`:**
```bat
builds\windows\build_windows_exe.bat
```
Run `dist\DeckBridge\DeckBridge.exe`. Keep the entire `dist\DeckBridge` directory together.

## Verification

GitHub Actions runs Python compilation and `python -m pytest -q` on Windows and macOS, then builds the Windows installer and macOS DMG. The macOS job also runs `python test_bridge.py --host-only` with a loopback HTTP server and simulated ADB. Branch and pull request builds do not publish releases.

The Android lifecycle checks require a physical phone running DeckBridge with USB debugging authorized. They stop and relaunch the app. On a dedicated Mac with only that phone connected, run `ANDROID_SERIAL=<serial> python3 test_bridge.py` using the serial from `adb devices`. Hosted runners do not exercise the phone or desktop permissions.

---

## HTTP API

| Method | Path | Notes |
|---|---|---|
| GET | `/health` | `agent_os` (`darwin` / `windows`), pairing status, discovery counters |
| POST | `/action` | `combo`, `media`, `text`, `key`. Requires `X-DeckBridge-Pair-Token` when paired |
| POST | `/v1/pairing/sessions` | Phone starts pairing |
| GET | `/v1/pairing/sessions/{id}` | Phone polls status |
| POST | `/v1/pairing/host/respond` | Operator approves/rejects |

### Action types

| `type` | Fields | Behaviour |
|---|---|---|
| `combo` | `keys: string[]` | Modifier + key chord (e.g. `["ctrl","c"]`) |
| `media` | `action: string` | `vol_up`, `vol_down`, `mute`, `play_pause`, `next_track`, `prev_track` |
| `text` | `text: string` | Unicode typing (max 4000 chars) |
| `key` | `key: string` | Single key: `enter`, `escape`, `tab`, `space`, `backspace`, `delete` |
| `audio_output_select` | `uid: string` | Switch macOS audio output (macOS only) |

---

## Console operator menu

Type a letter + Enter while `server.py` is running:

`h` help · `s` status · `p` pairing block · `a` approve · `r` reject · `u` unpair · `z` QR link · `q` quit

---

## Mac Bridge

The Mac connects **outbound** to the Android server on TCP 8767. `mac_bridge_client.py` tries ADB forwarding, the saved LAN address, the saved Tailscale address, Tailscale peer discovery and finally UDP discovery. Use only connections allowed by your network policy.

---

## State & environment

The agent stores state in `~/.deckbridge/`. `DECKBRIDGE_STATE_DIR` overrides server pairing and log storage. Mac Bridge and the update checker still read from the default directory. Other flags: `DECKBRIDGE_SKIP_FIREWALL`, `DECKBRIDGE_NO_CONSOLE_MENU`, `DECKBRIDGE_HTTP_TRACE`, `DECKBRIDGE_DEBUG`.

---

## Changelog

[`CHANGELOG.md`](CHANGELOG.md) · [Releases](https://github.com/JUANES545/DeckBridgeAgent/releases)
