//! The idle process owns no profile, runtime or listener. Only one editor runs at a time.
use anyhow::{Result, ensure};
use std::{process::Command, ptr::null_mut, time::Instant};
use tray_icon::menu::MenuEvent;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, MSG, MWMO_INPUTAVAILABLE, MsgWaitForMultipleObjectsEx, PM_REMOVE,
    PeekMessageW, QS_ALLINPUT, TranslateMessage, WM_QUIT,
};

pub const RETURN_TO_TRAY: u8 = 20;

pub fn single_instance(editor: bool) -> Result<Option<std::os::windows::io::OwnedHandle>> {
    use std::os::windows::io::{FromRawHandle, OwnedHandle};
    use windows_sys::Win32::{
        Foundation::{ERROR_ALREADY_EXISTS, GetLastError},
        System::Threading::CreateMutexW,
    };
    let name = if editor {
        "DeckBridgeEditorMutex"
    } else {
        "DeckBridgeAgentMutex"
    };
    let wide: Vec<u16> = name.encode_utf16().chain([0]).collect();
    // Keep the kernel object alive until the owning process shuts down.
    unsafe {
        let handle = CreateMutexW(std::ptr::null(), 0, wide.as_ptr());
        if handle.is_null() {
            return Err(std::io::Error::last_os_error().into());
        }
        let exists = GetLastError() == ERROR_ALREADY_EXISTS;
        let owned = OwnedHandle::from_raw_handle(handle);
        Ok((!exists).then_some(owned))
    }
}

fn idle(smoke: bool) -> Result<Option<&'static str>> {
    let _icon = super::service::start_tray()?;
    let started = Instant::now();
    loop {
        let timeout = if smoke { 100 } else { u32::MAX };
        // This thread owns the tray-icon hidden window, not a Slint event loop.
        unsafe {
            let result = MsgWaitForMultipleObjectsEx(
                0,
                std::ptr::null(),
                timeout,
                QS_ALLINPUT,
                MWMO_INPUTAVAILABLE,
            );
            if result == u32::MAX {
                return Err(std::io::Error::last_os_error().into());
            }
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) != 0 {
                if msg.message == WM_QUIT {
                    return Ok(None);
                }
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        if let Ok(event) = MenuEvent::receiver().try_recv() {
            return Ok(match event.id.as_ref() {
                "exit" => None,
                "about" => Some("--editor-about"),
                _ => Some("--editor"),
            });
        }
        if smoke && started.elapsed().as_millis() >= 1500 {
            return Ok(Some("--editor-cycle"));
        }
    }
}

pub fn run(start_hidden: bool, smoke: bool) -> Result<()> {
    let exe = std::env::current_exe()?;
    let mut first = !start_hidden;
    let mut cycles = 0;
    loop {
        let mode = if first {
            first = false;
            "--editor"
        } else {
            let Some(mode) = idle(smoke)? else {
                return Ok(());
            };
            if smoke && cycles == 6 {
                return Ok(());
            }
            mode
        };
        let status = Command::new(&exe).arg(mode).status()?;
        if status.code() != Some(i32::from(RETURN_TO_TRAY)) {
            ensure!(
                status.success() && !smoke,
                "editor exited unexpectedly: {status}"
            );
            return Ok(());
        }
        cycles += 1;
    }
}
