"""
Windows system-tray icon and menu for DeckBridge.

Only imported on Windows — raises ImportError on other platforms so macOS
code paths are never accidentally affected.
"""

from __future__ import annotations

import sys

if sys.platform != "win32":
    raise ImportError("windows_tray is Windows-only")

import logging
import multiprocessing
import tempfile
import threading
from pathlib import Path
from typing import Callable

import pystray
from PIL import Image, ImageDraw

_LOG = logging.getLogger("deckbridge.tray")


def run_companion(port: int, channel) -> None:
    """One WebView per process, on its main thread. EOF means the tray exited."""
    import webview
    window = webview.create_window("DeckBridge", url=f"http://127.0.0.1:{port}/ui",
                                   width=700, height=440, min_size=(700, 440),
                                   background_color="#0d1117")

    def commands():
        try:
            while channel.recv() == "show":
                window.restore()
                window.show()
        except EOFError:
            window.destroy()

    with tempfile.TemporaryDirectory(prefix="deckbridge-webview-") as folder:
        threading.Thread(target=commands, daemon=True).start()
        webview.start(gui="edgechromium", private_mode=True, storage_path=folder)


def _tray_icon_image() -> Image.Image:
    """Load Windows tray icon (32×32 RGBA with color) or fall back."""
    candidates = [
        Path(__file__).resolve().parent / "builds" / "windows" / "tray_icon.png",
        Path(__file__).resolve().parent / "tray_icon.png",         # PyInstaller bundle
        Path(__file__).resolve().parent / "builds" / "mac" / "menubar_template.png",
        Path(__file__).resolve().parent / "menubar_template.png",
    ]
    for p in candidates:
        if p.exists():
            try:
                img = Image.open(p).convert("RGBA").resize((32, 32), Image.LANCZOS)
                _LOG.info("tray icon loaded from %s", p)
                return img
            except Exception as e:
                _LOG.warning("failed to load icon from %s: %s", p, e)

    # Programmatic fallback: blue square with a white 3x2 grid
    size = 22
    img = Image.new("RGBA", (size, size), (30, 100, 220, 255))
    draw = ImageDraw.Draw(img)
    # Draw a simple white grid (3 columns x 2 rows)
    cell_w = size // 3
    cell_h = size // 2
    for col in range(3):
        for row in range(2):
            x0 = col * cell_w + 2
            y0 = row * cell_h + 2
            x1 = x0 + cell_w - 4
            y1 = y0 + cell_h - 4
            draw.rectangle([x0, y0, x1, y1], fill=(255, 255, 255, 220))
    return img


class WindowsTray:
    """System-tray icon and right-click menu for DeckBridge on Windows.

    Call `run()` on the main thread — pystray.Icon.run() blocks like rumps.App.run().
    """

    def __init__(self, port: int = 8765) -> None:
        self._port = port
        self._trigger_pairing: Callable[[], None] | None = None
        self._trigger_forget: Callable[[], None] | None = None

        self._status_text: str = "Iniciando..."
        self._ip_text: str = ""
        self._window: multiprocessing.Process | None = None
        self._channel = None
        self._update_version: str | None = None
        self._update_url: str = ""
        self._agent_version: str = ""

        self._icon = pystray.Icon(
            "DeckBridge",
            _tray_icon_image(),
            "DeckBridge",
            menu=self._build_menu(),
        )

    # ------------------------------------------------------------------
    # Public API
    # ------------------------------------------------------------------

    def set_ux_callbacks(
        self,
        trigger_pairing_fn: Callable[[], None],
        trigger_forget_fn: Callable[[], None],
    ) -> None:
        self._trigger_pairing = trigger_pairing_fn
        self._trigger_forget = trigger_forget_fn

    def update_status(self, state: str, device_name: str | None, lan_ip: str) -> None:
        """Update status and IP lines in the tray menu.

        state values: "connected" | "paired" | "waiting_for_pairing" | "idle" | "error"
        """
        state_labels = {
            "connected": f"Verde  {device_name}",
            "paired": f"Amarillo  {device_name} (pareado)",
            "waiting_for_pairing": "Esperando confirmacion...",
            "idle": "Sin dispositivo pareado",
            "error": "Error",
        }
        self._status_text = state_labels.get(state, state)
        self._ip_text = f"{lan_ip}  :{self._port}" if lan_ip else ""
        # Rebuild menu so pystray picks up the updated text
        self._icon.menu = self._build_menu()
        _LOG.debug("tray update_status state=%s device=%s ip=%s", state, device_name, lan_ip)

    def notify_update_available(self, version: str, url: str) -> None:
        """Called from background thread when a new release is available."""
        self._update_version = version
        self._update_url = url
        self._icon.menu = self._build_menu()
        _LOG.info("tray: update menu item added for v%s", version)

    def set_agent_version(self, version: str) -> None:
        self._agent_version = version
        self._icon.menu = self._build_menu()

    def run(self) -> None:
        """Block the calling thread running the pystray event loop."""
        _LOG.info("tray icon starting")
        try:
            self._icon.run()
        finally:
            self._close_window()

    # ------------------------------------------------------------------
    # Menu builder
    # ------------------------------------------------------------------

    def _build_menu(self) -> pystray.Menu:
        version_ip_text = (
            f"{self._ip_text}  ·  v{self._agent_version}" if self._agent_version and self._ip_text
            else (self._ip_text or (f"v{self._agent_version}" if self._agent_version else ""))
        )
        items = [
            pystray.MenuItem("DeckBridge", None, enabled=False),
            pystray.MenuItem(self._status_text, None, enabled=False),
            pystray.MenuItem(version_ip_text, None, enabled=False),
            pystray.Menu.SEPARATOR,
            pystray.MenuItem("Abrir DeckBridge...", self.open_window_clicked),
            pystray.Menu.SEPARATOR,
            pystray.MenuItem("Parear con Android...", self.pair_clicked),
            pystray.MenuItem("Olvidar dispositivo", self.forget_clicked),
            pystray.Menu.SEPARATOR,
        ]
        if self._update_version:
            items.append(
                pystray.MenuItem(
                    f"Nueva version: v{self._update_version}",
                    self.update_clicked,
                )
            )
            items.append(pystray.Menu.SEPARATOR)
        items.append(pystray.MenuItem("Salir", self.quit_clicked))
        return pystray.Menu(*items)

    # ------------------------------------------------------------------
    # Menu action handlers
    # ------------------------------------------------------------------

    def open_window_clicked(self, icon: pystray.Icon, item: pystray.MenuItem) -> None:
        if self._window and self._window.is_alive():
            try:
                self._channel.send("show")
                return
            except OSError as exc:
                _LOG.debug("Window closing: %s", exc)
        self._close_window()
        receiver, self._channel = multiprocessing.Pipe(duplex=False)
        try:
            child = multiprocessing.Process(target=run_companion, args=(self._port, receiver), daemon=True)
            child.start()
            self._window = child
        except OSError as exc:
            self._channel.close()
            _LOG.error("Could not open companion: %s", exc)
            icon.notify("No se pudo abrir la ventana de DeckBridge.")
        finally:
            receiver.close()

    def _close_window(self):
        child, self._window = self._window, None
        if child is None:
            return
        self._channel.close()
        child.join(timeout=5)
        if child.is_alive():
            child.terminate()
            child.join()
        child.close()

    def pair_clicked(self, icon: pystray.Icon, item: pystray.MenuItem) -> None:
        if self._trigger_pairing is not None:
            threading.Thread(target=self._trigger_pairing, daemon=True).start()
        else:
            _LOG.warning("pair_clicked but no trigger_pairing callback set")

    def forget_clicked(self, icon: pystray.Icon, item: pystray.MenuItem) -> None:
        if self._trigger_forget is not None:
            threading.Thread(target=self._trigger_forget, daemon=True).start()
        else:
            _LOG.warning("forget_clicked but no trigger_forget callback set")

    def update_clicked(self, icon: pystray.Icon, item: pystray.MenuItem) -> None:
        import subprocess
        url = self._update_url or "https://github.com/JUANES545/DeckBridgeAgent/releases/latest"
        subprocess.Popen(["start", url], shell=True)
        try:
            from update_checker import dismiss_version
            if self._update_version:
                dismiss_version(self._update_version)
        except Exception:
            pass

    def quit_clicked(self, icon: pystray.Icon, item: pystray.MenuItem) -> None:
        _LOG.info("tray quit clicked")
        icon.stop()
