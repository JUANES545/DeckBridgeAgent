use crate::{Studio, View, confirm};
use anyhow::{Context, Result, ensure};
use deck_agent::studio::{Listener, Shutdown, Store};
use slint::{ComponentHandle, Image, Model, Rgb8Pixel, SharedPixelBuffer};
use std::{cell::RefCell, net::SocketAddr, rc::Rc, sync::mpsc, time::Duration};
use tray_icon::{
    Icon, TrayIcon, TrayIconBuilder,
    menu::{Menu, MenuEvent, MenuItem},
};

pub fn artwork(raw: &[u8]) -> Result<Image> {
    let mut decoder = png::Decoder::new(std::io::Cursor::new(raw));
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder.read_info()?;
    let mut data = vec![0; reader.output_buffer_size().context("invalid PNG size")?];
    let frame = reader.next_frame(&mut data)?;
    let mut pixels = SharedPixelBuffer::<slint::Rgba8Pixel>::new(frame.width, frame.height);
    for (src, dst) in data
        .chunks_exact(frame.color_type.samples())
        .zip(pixels.make_mut_bytes().as_chunks_mut::<4>().0)
    {
        let color = match src {
            [g] => [*g, *g, *g, 255],
            [g, a] => [*g, *g, *g, *a],
            [r, g, b] => [*r, *g, *b, 255],
            [r, g, b, a] => [*r, *g, *b, *a],
            _ => anyhow::bail!("unsupported PNG"),
        };
        dst.copy_from_slice(&color);
    }
    Ok(Image::from_rgba8(pixels))
}

fn ask(msg: &str) -> bool {
    rfd::MessageDialog::new()
        .set_title("DeckBridge Studio")
        .set_description(msg)
        .set_buttons(rfd::MessageButtons::YesNo)
        .show()
        == rfd::MessageDialogResult::Yes
}
fn qr(uri: &str) -> Result<Image> {
    let code = qrcode::QrCode::new(uri.as_bytes())?;
    let side = code.width() + 8;
    let mut buf = SharedPixelBuffer::<Rgb8Pixel>::new(side as u32, side as u32);
    for (i, p) in buf
        .make_mut_bytes()
        .as_chunks_mut::<3>()
        .0
        .iter_mut()
        .enumerate()
    {
        let (x, y) = (i % side, i / side);
        let black = (4..side - 4).contains(&x)
            && (4..side - 4).contains(&y)
            && code[(x - 4, y - 4)] == qrcode::Color::Dark;
        p.fill(if black { 0 } else { 255 });
    }
    Ok(Image::from_rgb8(buf))
}
struct Running {
    store: Store,
    stop: Shutdown,
    addr: SocketAddr,
    client_revision: String,
}
impl Drop for Running {
    fn drop(&mut self) {
        self.stop.shutdown();
    }
}
enum Event {
    Started(Running),
    Local(deck_agent::legacy::Shared),
    Versions(String),
    Stopped,
    Failed,
}
fn versions() -> String {
    let fetch = |repo: &str| -> Result<String> {
        let config = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(6)))
            .https_only(true)
            .max_redirects(0)
            .build();
        let client = ureq::Agent::new_with_config(config);
        let mut response = client
            .get(format!(
                "https://api.github.com/repos/JUANES545/{repo}/releases/latest"
            ))
            .header("User-Agent", "DeckBridge-Agent")
            .call()?;
        let raw = response
            .body_mut()
            .with_config()
            .limit(256 * 1024)
            .read_to_vec()?;
        let release: serde_json::Value = serde_json::from_slice(&raw)?;
        let tag = release["tag_name"].as_str().context("missing tag")?;
        ensure!(
            tag.starts_with('v')
                && tag.len() <= 32
                && tag[1..].split('.').count() == 3
                && tag[1..].split('.').all(|p| p.parse::<u32>().is_ok()),
            "invalid version"
        );
        Ok(tag.to_owned())
    };
    let get = |name| fetch(name).unwrap_or_else(|_| "no disponible".into());
    format!(
        "Publicadas · Agent {} · Android {}",
        get("DeckBridgeAgent"),
        get("DeckBridge")
    )
}
pub struct Runtime {
    pub used: Rc<std::cell::Cell<bool>>,
    timer: Option<slint::Timer>,
    pub tray: Rc<RefCell<Option<TrayIcon>>>,
    running: Rc<RefCell<Option<Running>>>,
    local_stop: LocalStop,
    worker: Worker,
    _folder: Option<tempfile::TempDir>,
}
type Worker = Rc<RefCell<Option<std::thread::JoinHandle<()>>>>;
type LocalStop = Rc<RefCell<Option<tokio::sync::oneshot::Sender<()>>>>;
impl Drop for Runtime {
    fn drop(&mut self) {
        self.timer.take();
        self.running.borrow_mut().take();
        self.local_stop.borrow_mut().take();
        if let Some(handle) = self.worker.borrow_mut().take() {
            let _ = handle.join();
        }
    }
}
pub(crate) fn start_tray() -> Result<TrayIcon> {
    let menu = Menu::new();
    for (id, label) in [
        ("open", "Abrir DeckBridge"),
        ("about", "Acerca de"),
        ("exit", "Salir"),
    ] {
        menu.append(&MenuItem::with_id(id, label, true, None))?;
    }
    let png = include_bytes!("../../../builds/windows/tray_icon.png");
    let mut reader = png::Decoder::new(std::io::Cursor::new(png)).read_info()?;
    let mut data = vec![0; reader.output_buffer_size().context("icon")?];
    let info = reader.next_frame(&mut data)?;
    let icon = Icon::from_rgba(data, info.width, info.height)?;
    Ok(TrayIconBuilder::new()
        .with_tooltip("DeckBridge Agent")
        .with_menu(Box::new(menu))
        .with_icon(icon)
        .build()?)
}
pub fn attach(
    ui: &Studio,
    view: Rc<RefCell<View>>,
    connected: bool,
    persistent: bool,
) -> Result<Runtime> {
    let folder = (!persistent).then(tempfile::tempdir).transpose()?;
    let path = if let Some(temp) = &folder {
        temp.path().to_owned()
    } else {
        let root = std::env::home_dir()
            .context("No se encontró la carpeta personal")?
            .join(".deckbridge");
        ensure!(!root.is_symlink(), "Directorio de datos no válido");
        let path = root.join("agent-v3");
        let mut dirs = std::fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            dirs.mode(0o700);
        }
        dirs.recursive(true).create(&path)?;
        path
    };
    let legacy = Rc::new(RefCell::new(None::<deck_agent::legacy::Shared>));
    let local = legacy.clone();
    let local_stop = LocalStop::default();
    let stop = local_stop.clone();
    let approval_code = Rc::new(RefCell::new(String::new()));
    let displayed = approval_code.clone();
    let running = Rc::new(RefCell::new(None::<Running>));
    let owner = running.clone();
    let worker = Rc::new(RefCell::new(None));
    let task = worker.clone();
    let pending = Rc::new(std::cell::Cell::new(false));
    let (tx, rx) = mpsc::channel();
    let weak = ui.as_weak();
    let live = running.clone();
    let busy = pending.clone();
    let current = view.clone();
    ui.set_status("Sin conexión. Elige la IPv4 privada de este equipo.".into());
    let path = RefCell::new(path);
    let used = Rc::new(std::cell::Cell::new(false));
    let interacted = used.clone();
    ui.on_service(move |cmd|{
        let Some(ui)=weak.upgrade()else{return};
        interacted.set(true);
        let result=(||->Result<()>{
            ensure!(!connected || cmd=="toggle","Modo de medición");
            if cmd=="updates"{
                if !ui.get_checking(){
                    ui.set_checking(true);
                    ui.set_versions("Consultando GitHub…".into());
                    let tx=tx.clone();
                    std::thread::spawn(move||{let _=tx.send(Event::Versions(versions()));});
                }
                return Ok(());
            }
            if cmd=="folder"{
                ensure!(!ui.get_online()&&!busy.get(),"Detén el servidor antes de cambiar el estado");
                if let Some(folder)=rfd::FileDialog::new().set_title("Carpeta privada de DeckBridge o carpeta vacía").pick_folder(){
                    let owner=deck_agent::state::Owner::acquire(&folder)?;
                    drop(owner);
                    *path.borrow_mut()=folder;
                    ui.set_status("Carpeta seleccionada para esta sesión · Sin conexión".into());
                }
                return Ok(());
            }
            if cmd=="legacy"{
                ensure!(!busy.get()&&!ui.get_online(),"Detén el servidor actual");
                let pairing_only=ui.get_pairing_only();
                let binding=if pairing_only {deck_agent::legacy::Classic::default()}else{
                    deck_agent::legacy::Classic{
                        http:std::net::SocketAddrV4::new(ui.get_address().trim().parse()?,ui.get_classic_port().trim().parse()?),
                        udp:ui.get_discovery_port().trim().parse()?,
                    }.validate()?
                };
                if !pairing_only && !ask(&format!("¿Activar HTTP en {} y descubrimiento UDP {}? El modo clásico envía el vínculo y las acciones sin cifrar. Usa solo una red privada de confianza. No se cambiará el firewall.",binding.http,binding.udp)){return Ok(());}
                let (signal,exit)=tokio::sync::oneshot::channel();
                *stop.borrow_mut()=Some(signal);
                busy.set(true);
                let tx=tx.clone();
                let path=path.borrow().clone();
                *task.borrow_mut()=Some(std::thread::spawn(move||{
                    let result=tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build()
                        .map_err(anyhow::Error::from).and_then(|rt|rt.block_on(deck_agent::legacy::run_classic(&path,binding,pairing_only,|db|{let _=tx.send(Event::Local(db));},exit)));
                    let _=tx.send(if result.is_ok(){Event::Stopped}else{Event::Failed});
                }));
                return Ok(());
            }
            let code=approval_code.borrow().clone();
            let revision=live.borrow().as_ref().map(|host|host.client_revision.clone()).unwrap_or_default();
            let approval=match cmd.as_str(){
                "shortcuts" if !ui.get_shortcuts()=>Some("¿Permitir atajos del catálogo, Intro y Escape? Actuarán en la aplicación enfocada."),
                "media" if !ui.get_media()=>Some("¿Permitir al teléfono controlar la reproducción y el volumen del equipo?"),
                "audio" if !ui.get_audio()=>Some("¿Permitir consultar y cambiar el audio, las sesiones o la salida de este equipo?"),
                "bridge" if !ui.get_bridging() && !ui.get_adb_serial().is_empty()=>Some("¿Consultar ADB para verificar el reenvío 8767 del dispositivo indicado y usarlo para Mac Bridge? No se crearán reenvíos."),
                "bridge" if !ui.get_bridging()=>Some("¿Conectar por HTTP al puerto 8767 de la IP indicada? El token viaja sin cifrar. Se guardará la IP privada tras la conexión. Usa solo un destino de confianza."),
                "forget"=>Some("¿Revocar el vínculo y retirar el perfil?"),
                "share"=>Some("¿Compartir el perfil actual con el teléfono vinculado? Incluye texto e imágenes."),
                "accept" if ui.get_legacy()=>Some("¿Coinciden el teléfono y el código? Aprueba solo si coinciden."),
                "accept"=>Some("¿Aceptar la revisión mostrada y compartirla con el teléfono?"),
                _=>None,
            };
            if approval.is_some_and(|prompt|!ask(prompt)){return Ok(());}
            if let Some(db)=local.borrow().as_ref(){
                if cmd=="toggle"{
                    busy.set(true);
                    stop.borrow_mut().take();
                    return Ok(());
                }
                let mut db=db.try_lock().map_err(|_|anyhow::anyhow!("Ocupado"))?;
                match cmd.as_str(){
                    "pair" if ui.get_inviting()=>{db.cancel_qr();ui.set_inviting(false);ui.set_qr(Image::default());}
                    "pair"=>{ui.set_qr(qr(&db.qr()?)?);ui.set_inviting(true);}
                    "accept"|"reject"=>db.respond(&code,cmd=="accept")?,
                    "forget"=>db.unpair()?,
                    "bridge" if db.bridge_active()=>db.stop_bridge(),
                    "bridge"=>db.start_bridge(ui.get_peer().parse()?,ui.get_adb_serial().as_str())?,
                    "shortcuts" if db.paired() => db.shortcuts = !ui.get_shortcuts(),
                    "media" if db.paired() => db.media = !ui.get_media(),
                    "audio" if db.paired() => db.audio = !ui.get_audio(),
                    _=>anyhow::bail!("Opción no disponible"),
                }
                return Ok(());
            }
            ensure!(!ui.get_pairing_only(),"Solo vinculación local");
            if cmd=="toggle"&&!connected&&!ui.get_online()&&!ask("¿Activar HTTPS en la dirección indicada, puerto 8768? No se modificarán las reglas de red."){return Ok(());}
            let mut live=live.borrow_mut();
            if cmd=="toggle"{
                ensure!(!busy.get(),"Espera a que termine la operación");
                if let Some(old)=live.take(){
                    busy.set(true);old.stop.shutdown();
                    ui.set_inviting(false);ui.set_qr(Image::default());
                    return Ok(());
                }
                let addr=if connected {std::net::SocketAddrV4::new(std::net::Ipv4Addr::LOCALHOST,0)}else{std::net::SocketAddrV4::new(ui.get_address().trim().parse()?,8768)};
                busy.set(true);
                let tx=tx.clone();let path=path.borrow().clone();
                *task.borrow_mut()=Some(std::thread::spawn(move||{
                    let outcome=(||->Result<()>{
                        let rt=tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build()?;
                        rt.block_on(async{
                            let host=Listener::bind(addr,&path).await?;
                            if connected {
                                use std::io::Write;
                                let mut db=host.state.lock().unwrap();
                                let mut file=tempfile::NamedTempFile::new_in(&path)?;
                                file.write_all(db.invite(host.addr)?.as_bytes())?;
                                file.persist_noclobber(path.join("invite.uri"))?;
                            }
                            let service=Running{store:host.state.clone(),addr:host.addr,stop:host.shutdown.clone(),client_revision:String::new()};
                            if tx.send(Event::Started(service)).is_err(){return Ok(());}
                            host.serve().await
                        })
                    })();
                    let _=tx.send(if outcome.is_ok(){Event::Stopped}else{Event::Failed});
                }));
                return Ok(());
            }
            let host=live.as_ref().context("Studio detenido")?;
            let mut state=host.store.try_lock().map_err(|_|anyhow::anyhow!("Studio ocupado"))?;
            match cmd.as_str(){
                "pair" if state.remaining()>0=>state.cancel(),
                "pair"=>ui.set_qr(qr(&state.invite(host.addr)?)?),
                "forget"=>state.forget()?,
                "media"|"shortcuts"|"audio"=>{
                    ensure!(state.paired()?,"Vincula un teléfono primero");
                    if cmd == "media" {
                        state.media = !ui.get_media();
                        ui.set_media(state.media);
                    } else if cmd == "shortcuts" {
                        state.shortcuts = !ui.get_shortcuts();
                        ui.set_shortcuts(state.shortcuts);
                    } else {
                        state.audio = !ui.get_audio();
                        ui.set_audio(state.audio);
                    }
                }
                "withdraw"=>state.publish(None)?,
                "share"=>{
                    let editor=current.borrow();
                    ensure!(!editor.pending(&ui),"Aplica tus cambios primero");
                    state.publish(Some(editor.editor.profile()))?;
                }
                "review"=>{
                    let bytes=state.pending.as_deref().context("No hay propuesta")?;
                    ensure!(deck_core::digest(bytes)==revision,"La propuesta cambió");
                    ui.set_review(serde_json::to_string_pretty(&deck_core::decode(bytes)?)?.into());
                }
                "accept"|"reject"=>{
                    ensure!(cmd!="accept"||(!ui.get_review().is_empty()&&revision==host.client_revision),"Revisa el perfil actual");
                    state.review(&revision,cmd=="accept")?;
                    ui.set_review("".into());
                }
                _=>{}
            }
            Ok(())
        })();
        ui.set_message(match result{Ok(())=>"".into(),Err(e)=>format!("No se pudo completar: {e}").into()});
    });
    let timer = slint::Timer::default();
    let weak = ui.as_weak();
    let tray = Rc::new(RefCell::new(None));
    let icon = tray.clone();
    let mut attempted = false;
    timer.start(
        slint::TimerMode::Repeated,
        Duration::from_millis(250),
        move || {
            let Some(ui) = weak.upgrade() else { return };
            if ui.window().is_visible() && ui.get_artwork().row_count()==0
                && let Err(e)=view.borrow().restore_artwork(&ui) {
                ui.set_message(format!("No se pudieron restaurar los iconos: {e}").into());
            }
            if !attempted {
                attempted = true;
                match start_tray() {
                    Ok(item) => *icon.borrow_mut() = Some(item),
                    Err(_) => ui
                        .set_message("Bandeja no disponible. Cierra la ventana para salir.".into()),
                }
            }
            while let Ok(event) = MenuEvent::receiver().try_recv() {
                if event.id.as_ref() == "exit" {
                    if (!view.borrow().editor.dirty() && !view.borrow().pending(&ui)) || confirm() {
                        running.borrow_mut().take();
                        let _ = slint::quit_event_loop();
                    }
                } else {
                    ui.set_about(event.id.as_ref() == "about");
                    let _ = ui.show();
                }
            }
            while let Ok(event) = rx.try_recv() {
                if let Event::Versions(text)=event{
                    ui.set_checking(false);
                    ui.set_versions(text.into());
                    continue;
                }
                pending.set(false);
                match event {
                    Event::Local(db)=>{
                        ui.set_online(true);
                        ui.set_legacy(true);
                        *legacy.borrow_mut()=Some(db);
                    }
                    Event::Started(host) => {
                        ui.set_online(true);
                        if connected {
                            use std::io::Write;
                            let state=host.store.lock().unwrap();
                            assert!(!ui.window().is_visible());
                            println!("{}",serde_json::json!({"port":host.addr.port(),"folder":state.owner.folder,"pin":state.host_id}));
                            std::io::stdout().flush().unwrap();
                        }
                        *running.borrow_mut() = Some(host);
                    }
                    other => {
                        running.borrow_mut().take();
                        legacy.borrow_mut().take();
                        ui.set_legacy(false);
                        ui.set_bridging(false);
                        ui.set_online(false);
                        ui.set_paired(false);
                        ui.set_pending(false);
                        ui.set_review("".into());
                        ui.set_inviting(false);
                        ui.set_qr(Image::default());
                        ui.set_fingerprint("".into());
                        ui.set_incoming("".into());
                        ui.set_status(
                            if matches!(other, Event::Failed) {
                                "No se pudo iniciar. Revisa la IP, los puertos y la carpeta elegida."
                            } else {
                                "Studio detenido"
                            }
                            .into(),
                        );
                        ui.set_recent("".into());
                    }
                }
            }
            // Always consume startup and shutdown events, even if the user closed the window.
            if !ui.window().is_visible() && !ui.get_inviting(){return;}
            if let Some(db)=legacy.borrow().as_ref()&&let Ok(mut db)=db.try_lock(){
                let request=db.pending();
                ui.set_paired(db.paired());
                ui.set_pending(request.is_some());
                ui.set_media(db.media);
                ui.set_shortcuts(db.shortcuts);
                ui.set_audio(db.audio);
                ui.set_bridging(db.bridge_active());
                ui.set_saved_peer(db.saved_peer.map(|ip|ip.to_string()).unwrap_or_default().into());
                let latest=db.last_result.map(|code|format!("Última acción · HTTP {code}")).unwrap_or_default();
                ui.set_recent(format!("{} {latest}",db.bridge_status).into());
                if !db.has_qr(){ui.set_inviting(false);ui.set_qr(Image::default());}
                let (name,code)=request.unwrap_or_default();
                let label=if db.paired(){"Vinculado"}else{"Sin vincular"};
                ui.set_status(format!("{label} · {}",db.address()).into());
                ui.set_incoming(if code.is_empty(){"Esperando solicitud del teléfono".into()}else{format!("Comprueba el código de {name}: {code}").into()});
                *displayed.borrow_mut()=code;
            }
            if let Some(host) = running.borrow_mut().as_mut()
                && let Ok(s) = host.store.try_lock()
            {
                let remaining = s.remaining();
                let Ok(paired) = s.paired() else {
                    ui.set_status("No se pudo leer el vínculo".into());
                    return;
                };
                ui.set_paired(paired);
                ui.set_media(s.media);
                ui.set_shortcuts(s.shortcuts);
                ui.set_audio(s.audio);
                let latest=match s.last_result {
                    Some((code,when))=>format!("Última acción: {} · HTTP {code} · hace {} s",
                        match code{200=>"confirmada",403=>"no autorizada",409=>"conflicto o resultado incierto",_=>"fallida"},when.elapsed().as_secs()),
                    None=>"Sin acciones".to_owned(),
                };
                ui.set_recent(format!("Protocolo 1 · {} · {latest}",deck_agent::studio::VERSION).into());
                ui.set_pending(s.pending.is_some());
                if remaining == 0 && ui.get_inviting() {
                    ui.set_qr(Image::default());
                }
                ui.set_inviting(remaining > 0);
                ui.set_fingerprint(format!("SHA-256: {}", s.host_id).into());
                let label = if remaining > 0 {
                    format!("Escanea en Equipos · {remaining} s")
                } else if let Some(last) = s.last_contact {
                    format!(
                        "Vinculado · Último contacto hace {} s",
                        last.elapsed().as_secs()
                    )
                } else if paired {
                    "Vinculado · Esperando conexión".to_owned()
                } else {
                    "Sin vincular".to_owned()
                };
                ui.set_status(format!("{} · {label}", host.addr).into());
                let revision = s
                    .proposal
                    .as_ref()
                    .and_then(|p| p["revision"].as_str())
                    .unwrap_or_default();
                if revision != host.client_revision || s.pending.is_none() {
                    ui.set_review("".into());
                }
                host.client_revision = revision.to_owned();
                let proposal = s
                    .proposal
                    .as_ref()
                    .and_then(|p| p["status"].as_str())
                    .unwrap_or("—");
                ui.set_incoming(
                    format!(
                        "Propuesta: {proposal} {}\nPerfil compartido: {}",
                        host.client_revision,
                        s.revision().unwrap_or_else(|| "—".into())
                    )
                    .into(),
                );
            }
        },
    );
    Ok(Runtime {
        used,
        timer: Some(timer),
        tray,
        running: owner,
        local_stop,
        worker,
        _folder: folder,
    })
}
