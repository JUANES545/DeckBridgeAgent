# DeckBridge Studio

## DeckBridge Agent 3

Follow the [desktop setup](README.md#connect-your-phone) to pair with the [Android client](https://github.com/JUANES545/DeckBridge). Studio starts offline. Choose the computer's private or Tailscale IPv4 address, then **Activar HTTPS**. The certificate identifies that address. If you need a different address, use **Estado…** to select a separate empty private directory while offline. The folder choice applies to this session.

DeckBridge stores the identity, pairing verifier and receipt database under `~/.deckbridge/agent-v3`. Keep the folder private. Desktop grants reset when you stop the server. **Olvidar** revokes the current phone. Closing the window does not stop an active listener.

`deck-mcp` takes one argument: an empty private directory or a directory it created earlier. Use a different directory from the desktop app. MCP communicates over stdio only. Imported decks never grant desktop permissions.

## Python reference (2.x)

The remaining sections describe the earlier implementation and its protocol examples.

## Pair on a LAN or Tailscale

1. Launch the installed Windows or macOS build from this branch. The mode picker starts offline, including at login. Enter your computer's IPv4 address and choose **Activar Studio**. The explicit **Usar LAN clásica (HTTP)…** option is for older clients and requires confirmation. A Studio error never starts HTTP. For [source builds](DEVELOPMENT.md#quick-start), run `python server.py --studio --host <computer-ipv4>` for the window or `python studio.py --host <computer-ipv4>` for a console. The packaged executable also accepts `--studio --host <computer-ipv4>` for direct activation.
2. Choose a specific private address on the computer. For Tailscale, connect both devices to the same tailnet and use the computer's stable `100.x` address. Your network policy must permit TCP `8768`. Studio does not start ADB, broadcast discovery, change routes or modify firewall rules.
3. Select **Vincular** (`pair` in the console). Open **Equipos** in Android and scan the QR privately within two minutes. **Cancelar QR** invalidates the visible invitation. If it expires, select **Vincular** again. Check the date, time and time zone on both devices if Android rejects the certificate. Never share screenshots or terminal history containing an invitation.
4. Confirm the address and fingerprint on Android. If either changes, stop and check the computer. **Vinculado** indicates a saved pairing, not continuous connectivity. Use **Olvidar** (`forget`, then `REVOKE`) to revoke the phone and withdraw its profile. **Detener Studio** or closing the window stops the listener but retains the pairing.

The local state directory is `~/.deckbridge/studio` or `<DECKBRIDGE_STATE_DIR>/studio`. Keep it private to your OS account. `identity.pem` holds the private key and certificate. `studio.sqlite3` stores a verifier, not the phone's bearer token, and durable action receipts. A certificate has one IPv4 SAN. To use another IP, choose a separate state directory and pair again. Do not copy pairing files or modify the OS trust store.

## Local permissions and controls

Without a catalog, Studio offers supported keyboard and media controls to the paired phone, but no app launches, OBS shortcuts, active-app reporting or MCP execution. On macOS, grant Accessibility to the process running Studio to enable keyboard controls. A reported action success means dispatch finished, not that an external application changed state.

Create `catalog.json` inside the Studio state directory, then restart Studio. Only add apps and shortcuts you trust. Example for Windows:

```json
{
  "active_app": false,
  "apps": {
    "notes": {"label": "Notepad", "path": "C:\\Windows\\System32\\notepad.exe"}
  },
  "obs_hotkeys": {
    "preview": {"label": "Preview scene", "keys": ["ctrl", "shift", "9"]}
  },
  "mcp": {
    "open_notes": {"type": "app_launch", "app_id": "notes"},
    "quieter": {"type": "media", "action": "vol_down"}
  }
}
```

Use an absolute local `.exe` or `.app` path, such as `/System/Applications/TextEdit.app` on macOS. The phone sends only an ID, never a launch command or arguments. Configure the same global shortcut in OBS. `obs_hotkeys` sends key chords; other applications may also handle those chords. Avoid conflicting shortcuts.

For native OBS WebSocket v5 access, enable authentication in OBS, supply `DECKBRIDGE_OBS_PASSWORD` through the agent's process environment and add `"obs": {"port": 4455, "scenes": ["Preview", "Slides"]}` to the local catalog. Do not paste the password into a deck or commit it. Studio connects only to `127.0.0.1`, reports recording and streaming status and exposes only listed scenes. `{"type":"obs_scene","scene":"Slides"}` changes the live program scene and verifies it by reading it back. There is no WebSocket command to start recording or streaming. A disconnected OBS instance reports `connected:false`; an unconfigured integration reports `null`.

On Windows, add `"mixer":true` to opt in to sharing current audio session labels, volumes and mute states. Each session has an opaque ID, not a process path. Send `{"type":"mixer_set","id":"<current-id>","volume":35}` or replace `volume` with `muted:true`. Refresh the list when an app restarts; never persist mixer IDs in a profile. The system volume is a separate control.

`active_app` defaults to `false`. Opting in exposes only the lower-case Windows process basename or macOS bundle ID, not the window title or executable path. Windows playback status depends on an active system media session. macOS reports `null` without a supported playback source. Missing devices or permissions also yield `null`; clients should disable unavailable controls.

Android binds the exact reported identifier to a profile only when the user chooses it. The [six template examples](tests/fixtures/studio-active-apps.json) are simulated CI inputs, not a lookup table or an installation check. In particular, Games uses a fictional example, not a catch-all. The [sequence fixture](tests/fixtures/studio-sequence.json) exercises three independent permissions: importing the deck grants none, MCP needs explicit local action entries, and launch/OBS commands also need matching local targets. CI mocks the OS effects. Android controls whether a gesture is enabled and when each step runs.

## Share a deck

Choose **Editar perfil sin conexión…** at startup or **Editar perfil…** in Studio. Select a page, button or knob, edit its label and JSON properties, then choose **Aplicar** and **Guardar**. The root node edits the complete profile. Saving never sends a profile to Android. If another editor has changed the file, reopen it or save a separate copy.

Select **Compartir perfil…**, choose a reviewed `.deckbridge` file and confirm the snapshot. In the console, `share` reads `draft.deckbridge` in the Studio directory; type `SHARE` to approve. Check the profile contents first, including any literal text. Only the currently paired phone may download the snapshot. Editing the draft does not update it. **Retirar**, `withdraw`, forgetting the phone or exiting Studio stops further downloads. Android must preview and confirm import; downloading never executes the deck.

The editor accepts the Android v1 UTF-8 exchange format (up to 1 MiB, deck schema 4): 1–10 named or unnamed pages, a complete 1–6 by 1–6 grid per page and exactly three knobs in top/middle/bottom order. Controls use consecutive zero-based indices and globally unique IDs. Only catalog intents for media, combos, keys, navigation, no-op and literal text are accepted. Style, PNG backgrounds (up to 1280 px), button icons (up to 256 px), colors and tap/double/long sequences survive editing. Android runs sequences. Unsupported fields are rejected rather than silently dropped.

VS Code (command palette, quick open, sidebar), Discord (mute, deafen, switch) and Premiere (cut, export, save) use named combo intents with an empty payload. Android translates each intent to a Windows or macOS chord. Shortcuts go to the focused application, not necessarily the app named by the template. OBS shortcuts still require local catalog entries.

Each button gesture contains 1–8 steps. `waitMs` is an integer delay before the step (0–5000 ms, total at most 15000 ms). Alongside media, combo and key intent IDs, Studio accepts `studio.app_launch` with `app_id`, `studio.obs_hotkey` with `id`, or `studio.volume_set` with integer `volume` from 0 to 100. IDs match `[A-Za-z0-9_-]{1,64}`. The file cannot supply a path, command, host or permission. Android must check capabilities and local consent before dispatching each step; the computer resolves IDs only against its local catalog.

`folderPageId` references a button on a different page and cannot have gestures. A toggle needs `tap` and `alternate`; `activeColor` is a six-digit RGB hex color. `press` and `release` cannot coexist with other gestures on the same button. Each step may specify `condition` (`muted`, `unmuted`, `playing`, `paused`) and `repeat` (1–4). The limits of eight executions and 15000 ms include repeats.

### Incoming changes

An authenticated phone can propose a revision, not write a file. Choose **Revisar propuesta…** or type `review` and compare the profile name and SHA-256. Accepting stores `received-<revision>.deckbridge` and makes those exact bytes available to the phone. The original file and the MCP draft remain untouched. Rejecting or closing Studio drops the pending copy. If either side has changed the shared revision, fetch the new snapshot and resolve the differences before proposing again.

The Studio window shows elapsed time since the last authenticated request, not just whether a link is saved. **Consultar versiones** requests the latest public Agent and Android tags from GitHub on demand. No update installs automatically. Use the protocol and capability fields for compatibility, not the numerical similarity of the two release versions.

## Optional MCP stdio

Studio never installs or registers an MCP server. For an explicitly configured development environment, `requirements-mcp.txt` declares the optional SDK. A trusted local client can run `python studio_mcp.py` over stdio. Keep the state directory and OS account consistent with Studio. Do not expose stdio over a network bridge.

The optional editor runs from source, separate from the desktop binary. In a dedicated virtual environment, run `python -m pip install -r requirements-mcp.txt`. For this workspace only, select the virtual environment's Python executable as your client's stdio command and the absolute path to `studio_mcp.py` as its only argument. Start with `desktop_status`, then `create_profile` and `read_profile`. Stop the client to close stdio. No global registration or network port is required.

| Tool | Input and effect |
| --- | --- |
| `desktop_status` | Read capabilities and locally approved action IDs. |
| `create_profile` | `name` creates a media starter draft if none exists. |
| `read_profile` | Read the draft and its SHA-256 revision. The draft can contain private text. |
| `edit_profile` | Pass `revision`, `target` (`profile`, `page`, `button`, `knob`), a complete replacement object `value`, and zero-based `page` and `index` as needed. Replace the whole profile to add or remove pages. |
| `run_authorized` | Pass `action_id` from the local `mcp` map and a fresh `request_id` UUID. No action parameters, commands or paths are accepted from the client. |

The MCP editor cannot change permissions, pair a phone or publish a draft. A trusted operator still has to approve sharing in Studio.

## Wire contract

TLS 1.2 or later on the selected IPv4 address, port 8768. The QR has `deckbridge://studio?v=1&h=<ip>&p=8768&fp=<hex>&invite=<base64url>`. Verify the SHA-256 fingerprint of the leaf certificate DER, validity dates and IP SAN before sending any request. Never follow redirects, disable certificate checks globally or downgrade to LAN HTTP. POST bodies are UTF-8 JSON with `Content-Length` up to 32768 bytes, except `/config` (1 MiB plus 1024 bytes for its envelope).

| Route under `/studio/v1` | Contract |
| --- | --- |
| `POST /pair` | `{invite,mobile_device_id,mobile_display_name}` → `{ok:true,host_id,token}`. The host ID equals the lowercase fingerprint. All other routes require `Authorization: Bearer <token>`. |
| `GET /status` | `{ok,protocol:1,host_id,agent_os,agent_version,capabilities,volume,muted,playback,active_app,apps,obs_hotkeys}`. OS is `windows` or `darwin`. `agent_version` is the installed version string; use `protocol` and `capabilities` for compatibility. Catalog entries contain `id` and `label`. Measure round-trip latency on the client with a monotonic clock. |
| `POST /action` | `{id:<UUID>,action:<object>}` → `{ok,id,error?}`. Use `media.action`, `combo.keys`, `key.key`, `text.text`, `volume_set.volume` (integer 0–100), `app_launch.app_id` or `obs_hotkey.id`. Each object has a `type`. Android sequences use one UUID per step. |
| `GET /config` | `204` without a shared snapshot, otherwise `200` with the raw `.deckbridge` JSON and quoted SHA-256 `ETag`. |
| `POST /config` | With `profile_sync`, send `{base_revision,profile}`. Use `null` when nothing is shared. `202 {ok:true,pending:true,revision}` means waiting for review; `409` means `revision_conflict` or `pending_review`. |

`/status` also returns `obs`, `mixer`, `config_revision` (unquoted digest or null) and `config_proposal` (null or `{revision,status}` with `pending`, `accepted`, `rejected` or `conflict`). Check `obs_scene` and `mixer_set` capabilities before sending native actions.

On transport interruption, reuse the same UUID and action. Studio records a receipt before dispatch and replays completed results across restarts. HTTP `409 id_conflict` means the UUID was reused with a different action. `409 outcome_unknown` means execution may have started before interruption; inspect the desktop before retrying with a new ID. Other errors include `400 invalid_action`, `401 unauthorized`, `403 not_allowed` and `500 execution_failed`. Do not delete the database to clear uncertain actions.

`agent_version` comes from the first release heading in the bundled changelog. Source runs and untagged builds append `-dev`; if the changelog is unavailable Studio reports `dev`. A tagged build reports the plain version only when the tag matches the changelog. CI checks that value inside both packaged executables.

## Isolated phone integration

With both devices online, `python studio.py --window --host <desktop-tailnet-ip> --test-peer <phone-tailnet-ip>` checks the local Tailscale client's device list and accepts only that Android peer. The temporary listener uses a fresh identity and normal QR pairing. It accepts only `{"type":"test_echo"}` as an action. It cannot launch applications, type or change the volume. Closing the window discards the test pairing. No device is contacted by the test suite.

For a private integration handoff, omit `--window` and type `invite-file` at the console. Studio shows only a local filename inside the user-restricted temporary directory. The URI is single-use; the file expires after 120 seconds or on redemption. Never paste its contents into messages, logs or command arguments.

Add `--test-sync` alongside `--test-peer` to test incoming proposals with disposable profiles. It does not enable desktop action dispatch.

The echo receiver does not initialize native audio or playback sensors. In normal Windows mode, a separate process handles WinRT playback and Core Audio on one long-lived thread. A lost worker leaves HTTPS available and disables native telemetry for 30 seconds. Missing readings are `null`; the agent never retries a volume change automatically.

`python -X faulthandler -u -m tests.studio_soak` runs the Windows CI soak on loopback. It uses a temporary certificate, one phone pairing and 12 process restarts over at least five minutes. It deliberately drops acknowledgements and interrupts one native worker. A separate execution counter checks that replaying a receipt does not dispatch the action twice. The client reads native status but sends only test echoes. It never contacts a phone.
