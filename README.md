<p align="center"><img src="ui/agent.png" width="104" height="104" alt="DeckBridge Agent"></p>

# DeckBridge Agent

Use your Android phone as a shortcut pad for **Windows or macOS**. Tap a button in [DeckBridge for Android](https://github.com/JUANES545/DeckBridge) to run a keyboard shortcut, type a saved phrase or control media on your computer. On a Mac, you can also switch audio outputs.

**[Download the desktop agent](https://github.com/JUANES545/DeckBridgeAgent/releases/latest)** · [Android app](https://github.com/JUANES545/DeckBridge) · [Developer guide](DEVELOPMENT.md) · [Changelog](CHANGELOG.md)

## See how it works

Illustrated walkthrough, 24 seconds. This is not a screen recording.

https://github.com/user-attachments/assets/c0245fab-afc5-4aa8-a64e-263c72684ed2

## Install on your computer

| Platform | Download | Open DeckBridge |
| --- | --- | --- |
| Windows | `Windows-Setup.exe` | Run the installer, then open DeckBridge from the system tray. Allow network access only on a trusted private network. |
| macOS | `macOS.dmg` | Drag DeckBridge to Applications, launch it and click its menu bar icon. In **System Settings → Privacy & Security**, grant Accessibility and Input Monitoring. |

You don't need Python for either download.

**Studio preview (builds from this branch):** Launch DeckBridge, enter this computer's LAN or Tailscale IPv4 address and choose **Activar Studio**. No listener starts until you choose a mode. Select **Vincular** to pair over HTTPS or **Detener Studio** to stop. [Studio guide](STUDIO.md) covers local approvals, sharing a deck with Android and optional MCP tools. The latest public release may not include this preview.

## Connect your phone

For legacy clients, choose **Usar LAN clásica (HTTP)…** in preview builds. The following steps refer to that mode.

1. Connect both devices to the same trusted network. Open the agent and note its IPv4 address and port.
2. In DeckBridge on Android, choose your computer and the LAN connection. If discovery doesn't find it, enter the address and port shown by the agent (default `8765`).
3. Start pairing and confirm the device details before approving. For a QR invitation, choose **Parear** in the desktop window and scan the code with DeckBridge.
4. Try a volume button. Check **Acciones recientes** on the desktop to see whether the command arrived.

**Keep the agent on a trusted network.** Before pairing, it accepts LAN actions without a token. Pair promptly and don't expose the port to the internet. To disconnect permanently, choose **Olvidar dispositivo** and quit the agent if you won't pair another phone.

## Troubleshooting

| Symptom | What to check |
| --- | --- |
| The computer doesn't appear | Try its IPv4 address directly. LAN commands use TCP 8765 and discovery uses UDP 8766. Guest Wi-Fi may isolate devices. |
| Commands arrive but the Mac doesn't respond | Check Accessibility permission for the app you launched, then reopen it. |
| The Mac can't receive inbound connections | If your network policy allows it, use [Mac Bridge](DEVELOPMENT.md#mac-bridge). The Mac initiates the connection to the phone. |

For source builds, protocol details and test requirements, see the [developer guide](DEVELOPMENT.md).
