<p align="center"><img src="ui/agent.png" width="104" height="104" alt="DeckBridge Agent"></p>

# DeckBridge Agent

Use [DeckBridge on Android](https://github.com/JUANES545/DeckBridge) to control shortcuts, playback and audio on your computer. Build a deck offline, then choose which profile and controls to share with your phone.

**[Download DeckBridge Agent](https://github.com/JUANES545/DeckBridgeAgent/releases/latest)** · [Android app](https://github.com/JUANES545/DeckBridge/releases/latest) · [Changelog](CHANGELOG.md)

## Install

| Computer | Download | Start |
|---|---|---|
| Windows x64 | `Windows-Setup.exe` | Run Setup for your Windows account. Open DeckBridge from Start or the system tray. |
| Mac with Apple silicon | `macOS.dmg` | Drag DeckBridge to Applications. Open it from Applications and use the menu bar icon. |

DeckBridge Agent 3 runs natively in Rust. You don't need Python or a browser. If you're updating, quit DeckBridge first. The installer keeps your existing files. Version 3 stores its links separately, so pair once in the new app. Open your saved `.deckbridge` files with **Abrir…**.

## Connect your phone

1. Connect both devices to the same trusted network. Open **Studio** and enter the computer's private IPv4 address. `127.0.0.1` works only on the computer itself.
2. Select **Activar HTTPS** and confirm the address. Choose **Vincular**, then scan the QR code in **Equipos** on Android within two minutes. Check the certificate fingerprint on both devices.
3. Allow the controls you want for this session. On macOS, keyboard commands require Accessibility permission for DeckBridge. Try a playback control and check the last action result in Studio.

Closing the window keeps an active server running. Select **Detener** to stop listening, **Olvidar** to revoke the link or **Salir** to quit the app.

## Edit and share

Select a button or knob, change its label or properties and choose **Aplicar**. Use **Deshacer** to undo an edit and **Guardar copia…** to keep the original. **Compartir perfil** sends the selected deck to the paired phone. **Revisar** shows incoming changes before you accept them.

## Connection options

Studio uses HTTPS on TCP `8768`. It does not modify your firewall. If the phone cannot connect, check the address, network isolation, device clocks and access to that port.

For classic LAN, choose **Activar clásico** on a trusted private network. The default ports are TCP `8765` and UDP `8766`. Classic HTTP sends pairing and action data without encryption. On Mac, you can also select **Conectar Mac Bridge** to initiate the connection to the phone on port `8767`.

See [Studio and local permissions](STUDIO.md) or the [developer guide](DEVELOPMENT.md). The app includes Slint attribution under **Acerca de** and third-party notices in the installation.
