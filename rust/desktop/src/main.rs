#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]
use anyhow::{Context, Result};
use deck_core::{
    editor::{Editor, starter},
    parse,
};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
use std::cell::RefCell;
use std::rc::Rc;
mod service;
#[cfg(windows)]
mod tray;

slint::slint! {
    import { Button, LineEdit, TextEdit, AboutSlint } from "std-widgets.slint";
    export component Studio inherits Window {
        title: "DeckBridge Agent";
        in property <string> version;
        icon: @image-url("../../../ui/agent.png");
        min-width: 760px; min-height: 530px;
        preferred-width: 920px; preferred-height: 640px;
        in property <[string]> pads;
        in property <[image]> artwork;
        in property <[string]> knobs;
        in property <int> columns;
        in property <int> page;
        in property <int> pages;
        in property <int> selected;
        in property <string> heading;
        in-out property <string> label;
        in-out property <string> properties;
        in-out property <string> message;
        in-out property <bool> about;
        in-out property <bool> settings;
        in-out property <string> address: "127.0.0.1";
        in-out property <string> classic-port: "8765";
        in-out property <string> discovery-port: "8766";
        in-out property <string> adb-serial;
        in property <string> saved-peer;
        in property <bool> online;
        in property <bool> legacy;
        in property <bool> pairing-only;
        in property <bool> mac;
        in property <bool> bridging;
        in-out property <string> peer: "127.0.0.1";
        in property <bool> paired;
        in property <bool> pending;
        in property <string> review;
        in property <string> status;
        in property <string> fingerprint;
        in property <string> incoming;
        in property <image> qr;
        in property <bool> inviting;
        in property <bool> media;
        in property <bool> shortcuts;
        in property <bool> audio;
        in property <bool> checking;
        in property <string> versions;
        in property <string> recent;
        callback service(string);
        callback command(string, int);
        VerticalLayout {
            padding: 16px; spacing: 12px;
            HorizontalLayout {
                Text { text: root.heading; font-weight: 700; font-size: 19px; overflow: elide; vertical-alignment: center; }
                Button { text: "Abrir…"; clicked => {root.command("open",0);} }
                Button { text: "Guardar"; primary: true; clicked => {root.command("save",0);} }
                Button { text: "Guardar copia…"; clicked => {root.command("copy",0);} }
                Button { text: root.settings ? "Editor" : "Studio"; clicked => {root.about=false; root.settings=!root.settings;} }
                Button { text: root.about ? "Volver" : "Acerca de"; clicked => {root.about = !root.about;} }
            }
            if root.about : VerticalLayout {
                Text { text: "DeckBridge Agent " + root.version; horizontal-alignment: center; }
                AboutSlint {}
            }
            if root.settings && !root.about : VerticalLayout {
                spacing:8px;
                Text { text:root.pairing-only ? "Prueba local · Solo vinculación" : root.legacy ? "Clásico · HTTP sin cifrado" : "Studio HTTPS · Permisos locales por sesión"; font-size:18px; }
                if !root.online && !root.pairing-only: HorizontalLayout {
                    Text {text:"IPv4 local"; vertical-alignment:center;}
                    host := LineEdit { text <=> root.address; accessible-label:"IPv4 local para HTTPS o clásico"; accepted => {tcp.focus();} }
                    Text {text:"HTTP clásico"; vertical-alignment:center;}
                    tcp := LineEdit {text <=> root.classic-port; accessible-label:"Puerto HTTP clásico"; accepted => {udp.focus();}}
                    Text {text:"UDP"; vertical-alignment:center;}
                    udp := LineEdit {text <=> root.discovery-port; accessible-label:"Puerto UDP de descubrimiento"; accepted => {host.focus();}}
                }
                HorizontalLayout {
                    Button { text:root.online ? "Detener" : root.pairing-only ? "Iniciar prueba local" : "Activar HTTPS"; clicked => {root.service(root.pairing-only && !root.online ? "legacy" : "toggle");} }
                    if !root.online && !root.pairing-only: Button {text:"Activar clásico"; clicked => {root.service("legacy");}}
                    if !root.online && !root.pairing-only: Button {text:"Estado…"; clicked => {root.service("folder");}}
                    Button { text:root.inviting ? "Cancelar QR" : "Vincular"; enabled: root.online && !root.paired; clicked => {root.service("pair");} }
                    Button { text:"Olvidar"; enabled:root.paired; clicked => {root.service("forget");} }
                }
                Text {text:root.status; wrap:word-wrap;}
                Text {text:root.fingerprint; wrap:char-wrap;}
                if root.mac && root.legacy && root.paired && !root.pairing-only: HorizontalLayout {
                    Text {text:"Android · IPv4"; vertical-alignment:center;}
                    LineEdit {text <=> root.peer; enabled:!root.bridging; accessible-label:"IPv4 del teléfono vinculado"; accepted => {serial.focus();}}
                    if root.saved-peer != "" && !root.bridging: Button {text:root.saved-peer; accessible-label:"Usar destino guardado " + root.saved-peer; clicked => {root.peer=root.saved-peer;root.adb-serial="";}}
                    serial := LineEdit {text <=> root.adb-serial; enabled:!root.bridging; placeholder-text:"Serie ADB opcional"; accessible-label:"Serie USB para verificar reenvío ADB local";}
                    Button {text:root.bridging ? "Detener Mac Bridge" : "Conectar Mac Bridge"; clicked => {root.service("bridge");}}
                }
                if root.paired && !root.pairing-only: HorizontalLayout {
                    Button {text:root.media ? "Revocar multimedia" : "Permitir multimedia"; clicked => {root.service("media");}}
                    Button {text:root.shortcuts ? "Revocar atajos" : "Permitir atajos"; clicked => {root.service("shortcuts");}}
                    Button {text:root.audio ? "Revocar audio" : "Permitir audio"; clicked => {root.service("audio");}}
                }
                Text {text:root.recent; wrap:word-wrap;}
                if root.inviting: Image {source:root.qr; image-fit:contain; image-rendering:pixelated; accessible-label:"QR de un solo uso"; }
                if !root.inviting: Text {text:root.incoming; wrap:word-wrap; vertical-alignment:center;}
                if root.review != "": TextEdit {
                    text: root.review; read-only: true;
                    accessible-label: "Perfil propuesto por el teléfono";
                }
                HorizontalLayout {
                    Button {text:"Compartir perfil"; enabled:root.paired && !root.legacy; clicked => {root.service("share");} }
                    Button {text:"Retirar"; enabled:root.paired && !root.legacy; clicked => {root.service("withdraw");} }
                    if root.pending && !root.legacy && root.review == "": Button {text:"Revisar"; clicked => {root.service("review");}}
                    Button {text:"Aceptar"; enabled:root.pending && (root.legacy || root.review != ""); clicked => {root.service("accept");} }
                    Button {text:"Rechazar"; enabled:root.pending; clicked => {root.service("reject");} }
                }
                HorizontalLayout {
                    Button {text:"Consultar versiones"; enabled:!root.checking; clicked => {root.service("updates");}}
                    Text {text:root.versions; vertical-alignment:center; wrap:word-wrap;}
                }
            }
            if !root.about && !root.settings : HorizontalLayout {
                spacing: 16px;
                VerticalLayout {
                    spacing: 8px;
                    HorizontalLayout {
                        Button { text:"Anterior"; enabled: root.page > 0; clicked => {root.command("page",root.page - 1);} }
                        Text {text:"Página "+(root.page+1)+" / "+root.pages; horizontal-alignment:center; vertical-alignment:center;}
                        Button { text:"Siguiente"; enabled: root.page+1 < root.pages; clicked => {root.command("page",root.page + 1);} }
                    }
                    grid := Rectangle {
                        min-width: 325px; min-height: 310px;
                        property <length> side: min(self.width / root.columns, self.height / (root.pads.length / root.columns));
                        for pad[i] in root.pads: Button {
                            width: grid.side - 6px; height: self.width;
                            x: mod(i,root.columns)*grid.side;
                            y: floor(i / root.columns)*grid.side;
                            text: pad; primary: root.selected == i; icon:root.artwork[i];
                            accessible-label: "Botón " + (i+1) + ": " + pad;
                            clicked => {root.command("select",i);}
                        }
                    }
                    HorizontalLayout {
                        for knob[i] in root.knobs: Button {
                            text: "↻ " + knob; primary: root.selected == i+36;
                            accessible-label: "Perilla " + (i+1) + ": " + knob;
                            clicked => {root.command("select",i+36);}
                        }
                    }
                }
                VerticalLayout {
                    min-width: 345px; spacing: 8px;
                    Text {text:"Editar sin ejecutar acciones"; font-weight:700;}
                    LineEdit { text <=> root.label; accessible-label:"Etiqueta"; }
                    Text {text:"Propiedades JSON"; }
                    TextEdit { text <=> root.properties; accessible-label:"Propiedades JSON"; }
                    HorizontalLayout {
                        Button {text:"Perfil"; clicked => {root.command("select",39);} }
                        Button {text:"←"; accessible-label:"Mover antes"; enabled:root.selected > 0 && root.selected < 36; clicked => {root.command("move",-1);} }
                        Button {text:"→"; accessible-label:"Mover después"; enabled:root.selected+1 < root.pads.length; clicked => {root.command("move",1);} }
                        Button {text:"Deshacer"; clicked => {root.command("undo",0);} }
                        Button {text:"Aplicar"; primary:true; clicked => {root.command("apply",0);} }
                    }
                }
            }
            Text { text:root.message; wrap:word-wrap; }
        }
    }
}

struct View {
    editor: Editor,
    page: usize,
    selected: usize,
    original: (String, String),
}
fn confirm() -> bool {
    rfd::MessageDialog::new()
        .set_title("Cambios sin guardar")
        .set_description("¿Descartar los cambios pendientes?")
        .set_buttons(rfd::MessageButtons::YesNo)
        .show()
        == rfd::MessageDialogResult::Yes
}
impl View {
    fn item(&self) -> String {
        match self.selected {
            39 => String::new(),
            36..=38 => format!("/deck/knobs/{}", self.selected - 36),
            i => format!("/deck/pages/{}/buttons/{i}", self.page),
        }
    }
    fn refresh(&mut self, ui: &Studio) -> Result<()> {
        let profile = self.editor.profile();
        let deck = &profile["deck"];
        let pages = deck["pages"].as_array().unwrap();
        self.page = self.page.min(pages.len() - 1);
        let page = &pages[self.page];
        let labels = |v: &serde_json::Value| -> ModelRc<SharedString> {
            ModelRc::new(VecModel::from(
                v.as_array()
                    .unwrap()
                    .iter()
                    .map(|b| {
                        let s = b["label"].as_str().unwrap();
                        SharedString::from(if s.is_empty() { "—" } else { s })
                    })
                    .collect::<Vec<_>>(),
            ))
        };
        ui.set_heading(
            format!(
                "{}{}",
                profile["name"].as_str().unwrap(),
                if self.editor.dirty() { " *" } else { "" }
            )
            .into(),
        );
        ui.set_pads(labels(&page["buttons"]));
        self.restore_artwork(ui)?;
        ui.set_knobs(labels(&deck["knobs"]));
        ui.set_page(self.page as i32);
        ui.set_pages(pages.len() as i32);
        ui.set_columns(page["columns"].as_i64().unwrap_or(3) as i32);
        if profile.pointer(&self.item()).is_none() {
            self.selected = 0;
        }
        ui.set_selected(self.selected as i32);
        let mut item = profile.pointer(&self.item()).unwrap().clone();
        let key = if self.selected == 39 { "name" } else { "label" };
        let label = item
            .as_object_mut()
            .unwrap()
            .remove(key)
            .unwrap()
            .as_str()
            .unwrap()
            .to_owned();
        self.original = (label, serde_json::to_string_pretty(&item)?);
        ui.set_label(self.original.0.as_str().into());
        ui.set_properties(self.original.1.as_str().into());
        ui.set_message(
            if ui.get_online() {
                "Studio activo · Editar no ejecuta acciones"
            } else {
                "Sin conexión · Solo edición local"
            }
            .into(),
        );
        Ok(())
    }
    fn restore_artwork(&self, ui: &Studio) -> Result<()> {
        let icons = self.editor.profile()["deck"]["pages"][self.page]["buttons"]
            .as_array()
            .unwrap()
            .iter()
            .map(|b| {
                match b["iconToken"]
                    .as_str()
                    .filter(|v| v.starts_with("data:image/png;"))
                {
                    Some(data) => service::artwork(&deck_core::image(data, 256)?),
                    None => Ok(slint::Image::default()),
                }
            })
            .collect::<Result<Vec<_>>>()?;
        ui.set_artwork(ModelRc::new(VecModel::from(icons)));
        Ok(())
    }
    fn pending(&self, ui: &Studio) -> bool {
        ui.get_label().as_str() != self.original.0
            || ui.get_properties().as_str() != self.original.1
    }
    fn command(&mut self, ui: &Studio, cmd: &str, n: i32) -> Result<()> {
        if self.pending(ui) {
            if cmd == "undo" {
                if confirm() {
                    self.refresh(ui)?;
                }
                return Ok(());
            }
            let raw = ui.get_properties();
            let mut item = parse(raw.as_bytes())?;
            let label = ui.get_label().to_string();
            let key = if self.selected == 39 { "name" } else { "label" };
            item.as_object_mut()
                .context("Se esperaba un objeto")?
                .insert(key.into(), label.clone().into());
            if self.selected == 39 && item["deck"].get("profileName").is_some() {
                item["deck"]["profileName"] = label.into();
            }
            let mut next = self.editor.profile().clone();
            *next
                .pointer_mut(&self.item())
                .context("Selección inválida")? = item;
            self.editor.apply(next)?;
        }
        let dialog = || rfd::FileDialog::new().add_filter("DeckBridge", &["deckbridge"]);
        match cmd {
            "open" => {
                if self.editor.dirty() && !confirm() {
                    return Ok(());
                }
                if let Some(path) = dialog().pick_file() {
                    self.editor = Editor::open(&path)?;
                    self.page = self.editor.profile()["deck"]["activePageIndex"]
                        .as_u64()
                        .unwrap() as usize;
                    self.selected = 0;
                }
            }
            "copy" | "save" => {
                let path = if cmd == "save" {
                    self.editor.path().map(ToOwned::to_owned)
                } else {
                    None
                };
                if let Some(path) =
                    path.or_else(|| dialog().set_file_name("Media.deckbridge").save_file())
                {
                    self.editor.store(&path)?;
                }
            }
            "select" => self.selected = n as usize,
            "page" => {
                self.page = n as usize;
                self.selected = 0;
            }
            "move" => {
                let to = (self.selected as i32 + n) as usize;
                self.editor.reorder(self.page, self.selected, to)?;
                self.selected = to;
            }
            "undo" => self.editor.undo()?,
            _ => {}
        }
        self.refresh(ui)
    }
}

fn main() -> Result<std::process::ExitCode> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let flags: Vec<_> = args.iter().map(String::as_str).collect();
    let mode = flags.first().copied().unwrap_or_default();
    #[cfg(windows)]
    let _instance = if matches!(
        mode,
        "" | "--tray" | "--studio" | "--editor" | "--editor-about"
    ) {
        let Some(handle) = tray::single_instance(matches!(mode, "--editor" | "--editor-about"))?
        else {
            return Ok(std::process::ExitCode::SUCCESS);
        };
        Some(handle)
    } else {
        None
    };
    match flags.as_slice() {
        #[cfg(windows)]
        [] | ["--tray"] | ["--tray-smoke"] => {
            tray::run(!flags.is_empty(), mode == "--tray-smoke")?;
            return Ok(std::process::ExitCode::SUCCESS);
        }
        #[cfg(windows)]
        ["--editor" | "--editor-about" | "--editor-cycle"] => {}
        #[cfg(not(windows))]
        [] => {}
        ["--studio-check"] | ["--studio-check", _] => {
            if let Some(expected) = flags.get(1) {
                anyhow::ensure!(*expected == deck_agent::studio::VERSION, "version mismatch");
            }
            let dir = tempfile::tempdir()?;
            deck_agent::studio::check_identity(dir.path())?;
            Editor::new(starter("Media"))?;
            qrcode::QrCode::new(b"Studio")?;
            Studio::new()?;
            return Ok(std::process::ExitCode::SUCCESS);
        }
        ["--loopback-test"] => {
            tokio::runtime::Runtime::new()?.block_on(deck_agent::legacy::serve(true))?;
            return Ok(std::process::ExitCode::SUCCESS);
        }
        ["--smoke"]
        | ["--connected-smoke"]
        | ["--desktop-test"]
        | ["--studio"]
        | ["--studio", "--host", _]
        | ["--studio", "--host", _, "--window"] => {}
        _ => anyhow::bail!("unsupported DeckBridge arguments"),
    }
    let ui = Studio::new()?;
    ui.set_version(deck_agent::studio::VERSION.into());
    ui.set_about(mode == "--editor-about");
    ui.set_settings(matches!(mode, "--studio" | "--desktop-test"));
    ui.set_pairing_only(mode == "--desktop-test");
    if let Some(ip) = flags.get(2) {
        ui.set_address(ip.parse::<std::net::Ipv4Addr>()?.to_string().into());
    }
    ui.set_mac(cfg!(target_os = "macos"));
    let state = Rc::new(RefCell::new(View {
        editor: Editor::new(starter("Media"))?,
        page: 0,
        selected: 0,
        original: Default::default(),
    }));
    state.borrow_mut().refresh(&ui)?;
    let view = state.clone();
    let connected = mode == "--connected-smoke";
    let runtime = service::attach(
        &ui,
        state.clone(),
        connected,
        matches!(mode, "" | "--studio" | "--editor" | "--editor-about"),
    )?;
    if connected {
        ui.set_label("Unsaved draft".into());
    }
    if ui.get_pairing_only() {
        ui.invoke_service("legacy".into());
    }
    let used = runtime.used.clone();
    let touched = used.clone();
    let cold = Rc::new(std::cell::Cell::new(false));
    let unloaded = cold.clone();
    let managed = matches!(mode, "--editor" | "--editor-about" | "--editor-cycle");
    let tray = runtime.tray.clone();
    let weak = ui.as_weak();
    ui.on_command(move |cmd, n| {
        touched.set(true);
        if let Some(ui) = weak.upgrade()
            && let Err(e) = view.borrow_mut().command(&ui, &cmd, n)
        {
            ui.set_message(format!("No se aplicó: {e}").into());
        }
    });
    let weak = ui.as_weak();
    let close = Rc::new(move || {
        if managed
            && !used.get()
            && let Some(ui) = weak.upgrade()
            && !ui.get_online()
            && !ui.get_settings()
            && !ui.get_about()
            && ui.get_address() == "127.0.0.1"
            && ui.get_classic_port() == "8765"
            && ui.get_discovery_port() == "8766"
            && ui.get_peer() == "127.0.0.1"
            && !state.borrow().pending(&ui)
            && !state.borrow().editor.dirty()
        {
            unloaded.set(true);
            let _ = slint::quit_event_loop();
            return slint::CloseRequestResponse::HideWindow;
        }
        if tray.borrow().is_some() {
            if let Some(ui) = weak.upgrade() {
                ui.set_artwork(ModelRc::default());
            }
            return slint::CloseRequestResponse::HideWindow;
        }
        let view = state.borrow();
        if (view.editor.dirty() || weak.upgrade().is_some_and(|ui| view.pending(&ui))) && !confirm()
        {
            slint::CloseRequestResponse::KeepWindowShown
        } else {
            let _ = slint::quit_event_loop();
            slint::CloseRequestResponse::HideWindow
        }
    });
    let on_close = close.clone();
    ui.window().on_close_requested(move || on_close());
    ui.show()?;
    let _connected_probe = if connected {
        // A hide before run_event_loop_until_quit can enqueue an early exit.
        let startup = ui.as_weak();
        slint::Timer::single_shot(std::time::Duration::from_millis(350), move || {
            let ui = startup.upgrade().unwrap();
            ui.invoke_service("toggle".into());
            ui.hide().unwrap();
        });
        use std::io::{BufRead, Write};
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for command in std::io::stdin().lock().lines().map_while(Result::ok) {
                if tx.send(command).is_err() {
                    return;
                }
            }
            let _ = tx.send("quit".to_owned());
        });
        let timer = slint::Timer::default();
        let weak = ui.as_weak();
        timer.start(
            slint::TimerMode::Repeated,
            std::time::Duration::from_millis(100),
            move || {
                let Some(ui) = weak.upgrade() else { return };
                let Ok(cmd) = rx.try_recv() else { return };
                assert_eq!(ui.get_label().as_str(), "Unsaved draft");
                match cmd.as_str() {
                    "hide" => {
                        ui.hide().unwrap();
                        ui.set_artwork(ModelRc::default());
                    }
                    "show" => {
                        assert!(ui.get_online(), "listener startup lost while hidden");
                        ui.show().unwrap();
                    }
                    _ => {
                        slint::quit_event_loop().unwrap();
                        return;
                    }
                }
                assert_eq!(ui.window().is_visible(), cmd == "show");
                println!("ok");
                std::io::stdout().flush().unwrap();
            },
        );
        Some(timer)
    } else {
        None
    };
    if mode == "--editor-cycle" {
        slint::Timer::single_shot(std::time::Duration::from_secs(2), move || {
            close();
        });
    }
    let _probe = if mode == "--smoke" {
        ui.set_label("Unsaved draft".into());
        let timer = slint::Timer::default();
        let weak = ui.as_weak();
        let mut phase = 0;
        timer.start(
            slint::TimerMode::Repeated,
            std::time::Duration::from_secs(2),
            move || {
                let Some(ui) = weak.upgrade() else { return };
                phase += 1;
                if phase > 12 {
                    let _ = slint::quit_event_loop();
                } else if phase % 2 == 1 {
                    ui.hide().unwrap();
                    ui.set_artwork(ModelRc::default());
                } else {
                    assert_eq!(ui.get_label().as_str(), "Unsaved draft");
                    ui.show().unwrap();
                }
            },
        );
        Some(timer)
    } else {
        None
    };
    slint::run_event_loop_until_quit()?;
    drop(runtime);
    #[cfg(windows)]
    if cold.get() {
        return Ok(tray::RETURN_TO_TRAY.into());
    }
    Ok(std::process::ExitCode::SUCCESS)
}
