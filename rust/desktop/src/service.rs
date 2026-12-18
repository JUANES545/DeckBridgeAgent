use crate::{Studio, View, confirm};
use anyhow::{Context, Result, ensure};
use deck_agent::studio::{Listener, Shutdown, Store};
use slint::{ComponentHandle, Image, Rgb8Pixel, SharedPixelBuffer};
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
    Stopped,
    Failed,
}
pub struct Runtime {
    timer: Option<slint::Timer>,
    pub tray: Rc<RefCell<Option<TrayIcon>>>,
    running: Rc<RefCell<Option<Running>>>,
    worker: Worker,
    _folder: tempfile::TempDir,
}
type Worker = Rc<RefCell<Option<std::thread::JoinHandle<()>>>>;
impl Drop for Runtime {
    fn drop(&mut self) {
        self.timer.take();
        self.running.borrow_mut().take();
        if let Some(handle) = self.worker.borrow_mut().take() {
            let _ = handle.join();
        }
    }
}
fn start_tray() -> Result<TrayIcon> {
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
        .with_tooltip("DeckBridge Preview")
        .with_menu(Box::new(menu))
        .with_icon(icon)
        .build()?)
}
pub fn attach(ui: &Studio, view: Rc<RefCell<View>>) -> Result<Runtime> {
    let folder = tempfile::tempdir()?;
    let path = folder.path().to_owned();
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
    ui.set_status(
        "Sin conexión. Elige una IPv4 privada de este equipo. El estado es temporal.".into(),
    );
    ui.on_service(move |cmd|{
        let Some(ui)=weak.upgrade()else{return};
        let result=(||->Result<()>{
            let mut live=live.borrow_mut();
            if cmd=="toggle"{
                ensure!(!busy.get(),"Espera a que termine la operación");
                if let Some(old)=live.take(){
                    busy.set(true);old.stop.shutdown();
                    ui.set_inviting(false);ui.set_qr(Image::default());
                    return Ok(());
                }
                let ip=ui.get_address().parse::<std::net::Ipv4Addr>()?;
                if !ask(&format!("¿Activar HTTPS en {ip}:8768? No se modificarán las reglas de red.")){return Ok(());}
                busy.set(true);
                let tx=tx.clone();let path=path.clone();
                *task.borrow_mut()=Some(std::thread::spawn(move||{
                    let outcome=(||->Result<()>{
                        let rt=tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build()?;
                        rt.block_on(async{
                            let host=Listener::bind(std::net::SocketAddrV4::new(ip,8768),&path).await?;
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
                "forget" if ask("¿Revocar el vínculo y retirar el perfil?")=>state.forget()?,
                "withdraw"=>state.publish(None)?,
                "share"=>{
                    let editor=current.borrow();
                    ensure!(!editor.pending(&ui),"Aplica tus cambios primero");
                    if ask("¿Compartir el perfil actual con el teléfono vinculado? Incluye texto e imágenes."){state.publish(Some(editor.editor.profile()))?;}
                }
                "accept"|"reject"=>state.review(&host.client_revision,cmd=="accept")?,
                _=>{}
            }
            Ok(())
        })();
        ui.set_message(match result{Ok(())=>"Vista previa · Estado temporal".into(),Err(e)=>format!("No se pudo completar: {e}").into()});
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
                pending.set(false);
                match event {
                    Event::Started(host) => {
                        ui.set_online(true);
                        *running.borrow_mut() = Some(host);
                    }
                    other => {
                        running.borrow_mut().take();
                        ui.set_online(false);
                        ui.set_paired(false);
                        ui.set_pending(false);
                        ui.set_inviting(false);
                        ui.set_qr(Image::default());
                        ui.set_fingerprint("".into());
                        ui.set_incoming("".into());
                        ui.set_status(
                            if matches!(other, Event::Failed) {
                                "No se pudo iniciar HTTPS. Revisa la IP y el puerto."
                            } else {
                                "Studio detenido"
                            }
                            .into(),
                        );
                    }
                }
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
                host.client_revision = s
                    .proposal
                    .as_ref()
                    .and_then(|p| p["revision"].as_str())
                    .unwrap_or_default()
                    .to_owned();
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
        timer: Some(timer),
        tray,
        running: owner,
        worker,
        _folder: folder,
    })
}
