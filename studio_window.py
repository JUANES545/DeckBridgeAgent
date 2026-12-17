"""Local-only Studio controls; the HTTP API cannot grant or withdraw consent."""
import hashlib
import time
import tkinter as tk
from pathlib import Path
from tkinter import filedialog, messagebox, ttk

import qrcode
from PIL import ImageTk

import studio_profiles as profiles


def show(host):
    root = tk.Tk()
    root.title("DeckBridge Studio")
    root.resizable(True, True)
    pane = ttk.Frame(root, padding=16)
    pane.pack(fill="both", expand=True)
    state = host.state
    address, port = host.server_address
    ttk.Label(pane, text=f"HTTPS · {address}:{port}").pack(anchor="w")
    ttk.Label(pane, text="SHA-256: " + state.host_id, wraplength=440).pack(anchor="w", pady=4)
    if host.peer:
        ttk.Label(pane, text=f"Echo-only test · {host.peer}").pack(anchor="w")
    status = ttk.Label(pane)
    status.pack(anchor="w", pady=8)
    image = ttk.Label(pane)
    image.pack(pady=4)
    row = ttk.Frame(pane)
    row.pack(fill="x")

    def pair():
        if not messagebox.askokcancel("Pair a phone", "Anyone who scans this QR can pair. "
                                     "Only show it to your phone. It expires in two minutes."):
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
            messagebox.showerror("Cannot display QR", str(exc))

    def revoke():
        if messagebox.askyesno("Forget phone", "Revoke this pairing and withdraw the shared profile?"):
            state.forget()

    def share():
        path = filedialog.askopenfilename(initialdir=host.folder, filetypes=[("DeckBridge", "*.deckbridge")])
        if not path:
            return
        try:
            profile = profiles.load(Path(path))
            raw = profiles.encode(profile)
            summary = (f"{ascii(profile['name'])} · {len(profile['deck']['pages'])} page(s)\n"
                       f"SHA-256: {hashlib.sha256(raw).hexdigest()}\n\n"
                       "This can include text actions. Allow the paired phone to download this snapshot?")
            if messagebox.askyesno("Share profile", summary, default="no"):
                host.share(raw)
        except (OSError, ValueError, RecursionError) as exc:
            messagebox.showerror("Cannot share profile", type(exc).__name__)

    def withdraw():
        with state.lock:
            state.config = None

    buttons = [ttk.Button(row, text=label, command=command) for label, command in (
        ("Pair phone", pair), ("Forget phone", revoke), ("Share profile…", share), ("Withdraw", withdraw))]
    for button in buttons:
        button.pack(side="left", padx=4)
    ttk.Label(pane, text="Close this window to stop Studio.").pack(anchor="w", pady=(12, 0))

    def refresh():
        paired = state.paired()
        invitation = state.invitation
        remaining = int(invitation[1] - time.monotonic()) if invitation else 0
        shared = state.config is not None
        if paired or remaining <= 0:
            image.configure(image="")
            image.photo = None
        message = "Paired" if paired else (f"Scan with DeckBridge · {remaining}s" if remaining > 0 else "Not paired")
        status.configure(text=message + (" · Profile available for download" if shared else ""))
        for button, enabled in zip(buttons, (not paired, paired, paired, shared)):
            button.configure(state="normal" if enabled else "disabled")
        root.after(1000, refresh)

    refresh()
    root.mainloop()
