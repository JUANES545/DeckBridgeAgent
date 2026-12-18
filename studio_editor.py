"""Local profile editor. Files, review snapshots and shared revisions stay separate."""
import copy
import hashlib
import json
import tkinter as tk
from pathlib import Path
from tkinter import filedialog, messagebox, ttk

import studio_profiles as profiles


def replace_item(profile, page, index, item, knob=False):
    edited = copy.deepcopy(profile)
    deck = edited["deck"]
    controls = deck["knobs"] if knob else deck["pages"][page]["buttons"]
    controls[index] = item
    profiles.encode(edited)
    return edited


def file_revision(path):
    return hashlib.sha256(path.read_bytes()).hexdigest() if path.exists() else None


def save(path, original, profile):
    raw = profiles.encode(profile)
    if file_revision(path) != original:
        raise ValueError("El archivo cambió en disco. Vuelve a abrirlo o guarda una copia.")
    profiles.write(path, raw)
    return hashlib.sha256(raw).hexdigest()


def open_editor(owner, folder):
    root = tk.Toplevel(owner)
    root.title("DeckBridge · Editor de perfiles")
    root.minsize(650, 440)
    root.columnconfigure(1, weight=1)
    root.rowconfigure(1, weight=1)
    path = folder / "draft.deckbridge"
    revision = file_revision(path)
    profile = profiles.example("Media")
    dirty = False
    selected = None
    bar = ttk.Frame(root, padding=8)
    bar.grid(row=0, column=0, columnspan=2, sticky="ew")
    tree = ttk.Treeview(root, show="tree", selectmode="browse", height=15)
    tree.column("#0", width=180)
    tree.grid(row=1, column=0, sticky="nsew", padx=8)
    form = ttk.Frame(root, padding=(0, 0, 8, 0))
    form.grid(row=1, column=1, sticky="nsew")
    title = ttk.Label(form, text="Selecciona un control")
    title.pack(anchor="w")
    label = ttk.Entry(form)
    label.pack(fill="x", pady=6)
    ttk.Label(form, text="Propiedades JSON · se validan antes de guardar").pack(anchor="w")
    source = tk.Text(form, width=48, height=16, undo=True, wrap="word", exportselection=False)
    source.pack(fill="both", expand=True)
    info = ttk.Label(root, padding=8, wraplength=600)
    info.grid(row=2, column=0, columnspan=2, sticky="ew")

    def refresh():
        tree.delete(*tree.get_children())
        tree.insert("", "end", iid="profile", text=profile["name"], open=True)
        for n, page in enumerate(profile["deck"]["pages"]):
            parent = f"page:{n}"
            tree.insert("profile", "end", iid=parent, text=page.get("name", f"Página {n+1}"), open=True)
            for i, button in enumerate(page["buttons"]):
                tree.insert(parent, "end", iid=f"button:{n}:{i}", text=button["label"] or "Sin acción")
        for i, knob in enumerate(profile["deck"]["knobs"]):
            tree.insert("profile", "end", iid=f"knob:0:{i}", text="↻ " + knob["label"])

    def select(event=None):
        nonlocal selected
        if not tree.selection():
            return
        next_id = tree.selection()[0]
        if next_id == selected:
            return
        if selected and modified() and not messagebox.askyesno(
                "Edición pendiente", "¿Descartar los cambios sin aplicar?", parent=root, default="no"):
            tree.selection_set(selected)
            return
        selected = next_id
        kind, *pos = selected.split(":")
        deck = profile["deck"]
        if kind == "profile":
            item = copy.deepcopy(profile)
            item["deck"].pop("profileName", None)
        elif kind == "page":
            item = dict(deck["pages"][int(pos[0])])
        else:
            controls = deck["knobs"] if kind == "knob" else deck["pages"][int(pos[0])]["buttons"]
            item = dict(controls[int(pos[1])])
        key = "name" if kind in ("page", "profile") else "label"
        title.configure(text="Nombre" if key == "name" else "Etiqueta")
        label.delete(0, "end")
        label.insert(0, item.pop(key, ""))
        source.delete("1.0", "end")
        source.insert("1.0", json.dumps(item, ensure_ascii=False, indent=2))
        source.edit_reset()
        source.edit_modified(False)
        label.original = label.get()

    def modified():
        return bool(selected and (source.edit_modified() or label.get() != label.original))

    def apply():
        nonlocal profile, dirty, selected
        if not selected or not modified():
            return True
        try:
            item = json.loads(source.get("1.0", "end-1c"), object_pairs_hook=profiles.unique)
            if not isinstance(item, dict):
                raise ValueError("Se esperaba un objeto JSON.")
            kind, *pos = selected.split(":")
            if kind == "profile":
                edited = item
                edited["name"] = label.get()
                if not isinstance(edited.get("deck"), dict):
                    raise ValueError("Falta deck.")
                edited["deck"]["profileName"] = label.get()
            elif kind == "page":
                edited = copy.deepcopy(profile)
                if label.get().strip():
                    item["name"] = label.get()
                edited["deck"]["pages"][int(pos[0])] = item
            else:
                item["label"] = label.get()
                edited = replace_item(profile, int(pos[0]), int(pos[1]), item, kind == "knob")
            profiles.encode(edited)
        except (ValueError, RecursionError) as exc:
            messagebox.showerror("No se pudo aplicar", str(exc), parent=root)
            return False
        profile, dirty = edited, True
        current, selected = selected, None
        refresh()
        tree.selection_set(current)
        select()
        info.configure(text="Cambios aplicados al borrador. Aún no se han guardado ni compartido.")
        return True

    def discard():
        return not (dirty or modified()) or messagebox.askyesno(
            "Cambios pendientes", "¿Descartar los cambios sin guardar?", parent=root, default="no")

    def load_file(target=None):
        nonlocal profile, path, revision, dirty, selected
        if not discard():
            return
        target = target or filedialog.askopenfilename(parent=root, initialdir=folder,
                                                       filetypes=[("DeckBridge", "*.deckbridge")])
        if not target:
            return
        try:
            new = Path(target)
            before = file_revision(new)
            data = profiles.load(new)
            if before != file_revision(new):
                raise ValueError("El archivo cambió al abrirlo.")
        except (OSError, ValueError, RecursionError) as exc:
            messagebox.showerror("No se pudo abrir", str(exc), parent=root)
            return
        profile, path, revision, dirty, selected = data, new, before, False, None
        refresh()
        tree.selection_set("profile")
        select()
        info.configure(text=path.name)

    def store(as_copy=False):
        nonlocal path, revision, dirty
        if not apply():
            return
        target = path
        if as_copy:
            chosen = filedialog.asksaveasfilename(parent=root, initialdir=folder, defaultextension=".deckbridge",
                                                  filetypes=[("DeckBridge", "*.deckbridge")])
            if not chosen:
                return
            target = Path(chosen)
        try:
            if target.suffix.lower() != ".deckbridge":
                raise ValueError("Usa la extensión .deckbridge.")
            revision = save(target, revision if target == path else file_revision(target), profile)
        except (OSError, ValueError) as exc:
            messagebox.showerror("No se pudo guardar", str(exc), parent=root)
            return
        path, dirty = target, False
        info.configure(text=f"Guardado: {path.name} · {revision[:12]} · No compartido")

    for text, callback in (("Abrir…", load_file), ("Aplicar", apply), ("Guardar", store),
                           ("Guardar copia…", lambda: store(True))):
        ttk.Button(bar, text=text, command=callback).pack(side="left", padx=4)
    tree.bind("<<TreeviewSelect>>", select)
    root.protocol("WM_DELETE_WINDOW", lambda: root.destroy() if discard() else None)
    if revision is not None:
        load_file(path)
        if not selected:
            root.destroy()
            return
    else:
        refresh()
        tree.selection_set("profile")
        select()
        info.configure(text="Borrador nuevo · Elige una página, botón o perilla para editar.")
    return root
