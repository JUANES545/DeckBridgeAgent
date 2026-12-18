"""Local-only Studio controls; the HTTP API cannot grant or withdraw consent."""
import hashlib
import json
import queue
import sqlite3
import sys
import tempfile
import threading
import time
import tkinter as tk
from pathlib import Path
from tkinter import filedialog, messagebox, ttk

import qrcode
from PIL import ImageTk

import studio_profiles as profiles


def check_bundle(expected_version=None):
    """Smoke check run inside each windowed executable without opening a listener."""
    from studio import studio_version
    from studio_state import StudioState, identity
    import studio_editor
    import websocket
    if expected_version and studio_version() != expected_version:
        raise RuntimeError("Studio metadata does not match the build")
    if sys.platform == "win32":
        from pycaw.pycaw import AudioUtilities
        from winrt.windows.media.control import GlobalSystemMediaTransportControlsSessionManager
        import psutil
    else:
        from AppKit import NSWorkspace
    with tempfile.TemporaryDirectory() as folder:
        _, fingerprint = identity(Path(folder), "127.0.0.1")
        state = StudioState(Path(folder), fingerprint)
        if state.paired() or not qrcode.make("Studio").size:
            raise RuntimeError("Invalid Studio bundle")
        profiles.encode(profiles.example("Media"))
        tk.Tcl().eval("info patchlevel")


def launch(*, allow_legacy: bool) -> bool:
    """Open the installed mode picker. Only explicit legacy consent returns True."""
    from studio import serve
    from studio_state import state_dir

    root = tk.Tk()
    root.title("DeckBridge Agent")
    pane = ttk.Frame(root, padding=20)
    pane.pack(fill="both", expand=True)
    ttk.Label(pane, text="Studio · HTTPS", font="TkHeadingFont").pack(anchor="w")
    ttk.Label(pane, text="Desactivado. Escribe la IPv4 local de la LAN o de Tailscale.",
              wraplength=420).pack(anchor="w", pady=(4, 12))
    ttk.Label(pane, text="IPv4 de este equipo · puerto 8768").pack(anchor="w")
    address = ttk.Entry(pane, width=36)
    address.pack(fill="x", pady=6)
    address.focus_set()
    legacy = False

    def activate():
        ip = address.get().strip()
        if not ip:
            messagebox.showerror("Studio", "Indica una IPv4 para activar Studio.", parent=root)
            return
        root.withdraw()
        try:
            serve(ip, state_dir(), None, window=True, owner=root)
        except (OSError, ValueError, sqlite3.Error) as exc:
            root.deiconify()
            messagebox.showerror("Studio no se inició",
                                 f"{exc}\nComprueba la IPv4, el puerto y la identidad del equipo.", parent=root)
            return
        root.destroy()

    def start_legacy():
        nonlocal legacy
        if messagebox.askyesno("LAN sin cifrar", "Este modo usa HTTP y detección LAN. "
                               "Úsalo solo en una red de confianza. ¿Continuar?", default="no", parent=root):
            legacy = True
            root.destroy()

    ttk.Button(pane, text="Activar Studio", command=activate).pack(fill="x", pady=4)
    def edit_offline():
        from studio_editor import open_editor
        editor = open_editor(root, state_dir())
        if editor:
            editor.grab_set()
    ttk.Button(pane, text="Editar perfil sin conexión…", command=edit_offline).pack(fill="x", pady=4)
    if allow_legacy:
        ttk.Separator(pane).pack(fill="x", pady=12)
        ttk.Button(pane, text="Usar LAN clásica (HTTP)…", command=start_legacy).pack(fill="x")
    root.mainloop()
    return legacy


def show(host, owner=None):
    root = tk.Toplevel(owner) if owner else tk.Tk()
    from update_checker import studio_version
    root.title(f"DeckBridge Studio · {studio_version()}")
    root.resizable(True, True)
    pane = ttk.Frame(root, padding=16)
    pane.pack(fill="both", expand=True)
    state = host.state
    address, port = host.server_address
    ttk.Label(pane, text=f"HTTPS · {address}:{port}").pack(anchor="w")
    ttk.Label(pane, text="SHA-256: " + state.host_id, wraplength=440).pack(anchor="w", pady=4)
    if host.peer:
        ttk.Label(pane, text=f"Solo prueba de conexión · {host.peer}").pack(anchor="w")
    status = ttk.Label(pane)
    status.pack(anchor="w", pady=8)
    image = ttk.Label(pane)
    image.pack(pady=4)
    row = ttk.Frame(pane)
    row.pack(fill="x")

    def pair():
        if not messagebox.askokcancel("Vincular teléfono", "Quien escanee el QR podrá vincularse. "
                                     "Muéstralo solo a tu teléfono. Caduca en dos minutos.", parent=root):
            return
        try:
            uri = state.invite(address, port)
            code = qrcode.QRCode(box_size=5, border=4)
            code.add_data(uri)
            image.photo = ImageTk.PhotoImage(code.make_image().convert("RGB"))
            image.configure(image=image.photo)
        except (ValueError, tk.TclError) as exc:
            with state.lock:
                state.invitation = None
            messagebox.showerror("No se pudo mostrar el QR", str(exc), parent=root)

    def revoke():
        if messagebox.askyesno("Olvidar teléfono", "¿Eliminar el vínculo y retirar el perfil compartido?",
                               parent=root, default="no"):
            state.forget()

    def share():
        path = filedialog.askopenfilename(parent=root, initialdir=host.folder, filetypes=[("DeckBridge", "*.deckbridge")])
        if not path:
            return
        try:
            profile = profiles.load(Path(path))
            raw = profiles.encode(profile)
            summary = (f"{profile['name']} · Páginas: {len(profile['deck']['pages'])}\n"
                       f"SHA-256: {hashlib.sha256(raw).hexdigest()}\n\n"
                       "Puede contener acciones de texto. ¿Permitir que el teléfono vinculado descargue esta copia?")
            if messagebox.askyesno("Compartir perfil", summary, default="no", parent=root):
                host.share(raw)
        except (OSError, ValueError, RecursionError) as exc:
            messagebox.showerror("No se pudo compartir el perfil", type(exc).__name__, parent=root)

    def withdraw():
        state.publish(None)

    def review():
        with state.lock:
            if state.pending is None:
                return
            proposal = json.loads(state.pending)
            revision = state.proposal["revision"]
        decision = messagebox.askyesnocancel(
            "Perfil recibido", f"{proposal['name']} · Páginas: {len(proposal['deck']['pages'])}\n"
            f"SHA-256: {revision}\n\n¿Guardar una copia y compartir esta revisión? "
            "No se ejecutarán las acciones. No para rechazar, Cancelar para revisar después.",
            parent=root, default="cancel")
        if decision is not None:
            try:
                state.review(revision, decision)
            except (ValueError, OSError, sqlite3.Error) as exc:
                messagebox.showerror("No se pudo aplicar la revisión", str(exc), parent=root)

    def edit():
        from studio_editor import open_editor
        editor = open_editor(root, host.folder)
        if editor:
            editor.grab_set()

    updates = queue.SimpleQueue()

    def check_versions():
        from update_checker import coordinated_versions
        update_button.configure(state="disabled")
        threading.Thread(target=lambda: updates.put(coordinated_versions()), daemon=True).start()

    buttons = [ttk.Button(row, text=label, command=command) for label, command in (
        ("Vincular", pair), ("Olvidar", revoke), ("Compartir perfil…", share), ("Retirar", withdraw))]
    for button in buttons:
        button.pack(side="left", padx=4)
    diagnostics = ttk.Label(pane, wraplength=420)
    diagnostics.pack(anchor="w", pady=8)
    if host.profile_sync:
        tools = ttk.Frame(pane)
        tools.pack(fill="x")
        ttk.Button(tools, text="Editar perfil…", command=edit).pack(side="left", padx=4)
        review_button = ttk.Button(tools, text="Revisar propuesta…", command=review, state="disabled")
        review_button.pack(side="left", padx=4)
        update_button = ttk.Button(tools, text="Consultar versiones", command=check_versions)
        update_button.pack(side="left", padx=4)
    ttk.Button(pane, text="Detener Studio", command=root.destroy).pack(fill="x", pady=(12, 0))

    def refresh():
        paired = state.paired()
        invitation = state.invitation
        remaining = int(invitation[1] - time.monotonic()) if invitation else 0
        shared = state.config is not None
        last = state.last_contact
        ago = f"Hace {int(time.monotonic() - last)} s" if last is not None else "Sin solicitudes autenticadas"
        diagnostics.configure(text=f"Protocolo 1 · {ago} · Revisión: {(state.revision or '—')[:12]}")
        if host.profile_sync:
            review_button.configure(state="normal" if state.pending else "disabled")
            if not updates.empty():
                versions = updates.get()
                update_button.configure(state="normal")
                messagebox.showinfo("Versiones publicadas", f"Este agente: {studio_version()}\n"
                                    f"Agent: {versions['agent'] or 'No disponible'}\n"
                                    f"Android: {versions['android'] or 'No disponible'}", parent=root)
        if paired or remaining <= 0:
            image.configure(image="")
            image.photo = None
        message = "Vinculado" if paired else (f"Escanea con DeckBridge · {remaining}s" if remaining > 0 else "Sin vincular")
        status.configure(text=message + (" · Perfil disponible" if shared else ""))
        for button, enabled in zip(buttons, (not paired, paired, paired, shared)):
            button.configure(state="normal" if enabled else "disabled")
        root.after(1000, refresh)

    refresh()
    root.wait_window()
