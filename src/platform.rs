//! Windows' own encryption, notifications and tray. Elsewhere the app runs without them.

#[cfg(windows)]
pub use windows::*;

#[cfg(windows)]
mod windows {
    use std::os::windows::process::CommandExt;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::ptr::{null, null_mut};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::{io, slice, thread};

    use eframe::egui::{Context, ViewportCommand};
    use tauri_winrt_notification::Toast;
    use tray_icon::menu::{Menu, MenuEvent, MenuItem};
    use tray_icon::{
        Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent,
    };
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{
        CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
    };
    use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, REG_SZ, RegSetKeyValueW};
    use windows_sys::Win32::System::Threading::CreateMutexW;

    const APP_ID: &str = "TgClient";

    /// Set by the menus' "Quit", closing the window only hides it.
    pub static QUIT: AtomicBool = AtomicBool::new(false);

    pub fn protect(bytes: &[u8]) -> io::Result<Vec<u8>> {
        crypt(bytes, |input, output| unsafe {
            CryptProtectData(
                input,
                null(),
                null(),
                null(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                output,
            )
        })
    }

    pub fn unprotect(bytes: &[u8]) -> io::Result<Vec<u8>> {
        crypt(bytes, |input, output| unsafe {
            CryptUnprotectData(
                input,
                null_mut(),
                null(),
                null(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                output,
            )
        })
    }

    fn crypt(
        bytes: &[u8],
        call: impl Fn(*const CRYPT_INTEGER_BLOB, *mut CRYPT_INTEGER_BLOB) -> i32,
    ) -> io::Result<Vec<u8>> {
        let input = CRYPT_INTEGER_BLOB {
            cbData: bytes.len() as u32,
            pbData: bytes.as_ptr().cast_mut(),
        };
        let mut output = CRYPT_INTEGER_BLOB {
            cbData: 0,
            pbData: null_mut(),
        };
        if call(&input, &mut output) == 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: on success Windows hands over `cbData` bytes that we must free.
        unsafe {
            let result = slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
            LocalFree(output.pbData.cast());
            Ok(result)
        }
    }

    pub fn show_in_folder(path: &Path) {
        // Explorer wants the quotes around the path only.
        let argument = format!("/select,\"{}\"", path.display());
        let _ = Command::new("explorer").raw_arg(argument).spawn();
    }

    pub fn pick_files(on_pick: impl FnOnce(Vec<PathBuf>) + Send + 'static) {
        // The dialog blocks until it is closed.
        thread::spawn(move || {
            if let Some(files) = rfd::FileDialog::new().pick_files() {
                on_pick(files);
            }
        });
    }

    pub fn show_window(ctx: &Context) {
        ctx.send_viewport_cmd(ViewportCommand::Visible(true));
        ctx.send_viewport_cmd(ViewportCommand::Minimized(false));
        ctx.send_viewport_cmd(ViewportCommand::Focus);
        ctx.request_repaint();
    }

    pub fn quit(ctx: &Context) {
        QUIT.store(true, Ordering::Relaxed);
        ctx.send_viewport_cmd(ViewportCommand::Visible(true));
        ctx.send_viewport_cmd(ViewportCommand::Close);
        ctx.request_repaint();
    }

    pub fn tray(ctx: &Context, (rgba, size): (Vec<u8>, u32)) -> Option<TrayIcon> {
        let (open, quit_item) = (
            MenuItem::new("Open", true, None),
            MenuItem::new("Quit", true, None),
        );
        let menu = Menu::with_items(&[&open, &quit_item]).ok()?;
        let icon = TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_menu_on_left_click(false)
            .with_tooltip("Feathergram")
            .with_icon(Icon::from_rgba(rgba, size, size).ok()?)
            .build()
            .ok()?;
        MenuEvent::set_event_handler(Some(Arc::new({
            let (ctx, quit_id) = (ctx.clone(), quit_item.id().clone());
            move |event: MenuEvent| {
                if event.id == quit_id {
                    quit(&ctx);
                } else {
                    show_window(&ctx);
                }
            }
        })));
        TrayIconEvent::set_event_handler(Some({
            let ctx = ctx.clone();
            move |event| {
                if let TrayIconEvent::Click {
                    button: MouseButton::Left,
                    button_state: MouseButtonState::Up,
                    ..
                } = event
                {
                    show_window(&ctx);
                }
            }
        }));
        Some(icon)
    }

    /// Lets the installer see that the app is running, see `AppMutex` in installer/feathergram.iss.
    pub fn announce() {
        let name: Vec<u16> = "Feathergram\0".encode_utf16().collect();
        // SAFETY: the name is zero-terminated. Windows drops the mutex when the app ends.
        unsafe { CreateMutexW(null(), 0, name.as_ptr()) };
    }

    /// Without this Windows would silently drop our notifications.
    pub fn register_notifications() {
        let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
        let key = wide(&format!("Software\\Classes\\AppUserModelId\\{APP_ID}"));
        let (name, value) = (wide("DisplayName"), wide("Feathergram"));
        // SAFETY: all strings are zero-terminated and outlive the call.
        unsafe {
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                key.as_ptr(),
                name.as_ptr(),
                REG_SZ,
                value.as_ptr().cast(),
                (value.len() * 2) as u32,
            );
        }
    }

    pub fn notify(title: String, text: String, on_click: impl Fn() + Send + 'static) {
        // Showing one can block for a while the first time.
        thread::spawn(move || {
            let _ = Toast::new(APP_ID)
                .title(&title)
                .text1(&text)
                .on_activated(move |_| {
                    on_click();
                    Ok(())
                })
                .show();
        });
    }
}

#[cfg(not(windows))]
mod other {
    use std::io;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    use eframe::egui::{Context, ViewportCommand};

    pub fn protect(bytes: &[u8]) -> io::Result<Vec<u8>> {
        Ok(bytes.to_vec())
    }

    pub fn unprotect(bytes: &[u8]) -> io::Result<Vec<u8>> {
        Ok(bytes.to_vec())
    }

    pub fn show_in_folder(path: &Path) {
        let program = if cfg!(target_os = "macos") {
            "open"
        } else {
            "xdg-open"
        };
        let _ = Command::new(program)
            .arg(path.parent().unwrap_or(path))
            .spawn();
    }

    pub fn pick_files(_: impl FnOnce(Vec<PathBuf>) + Send + 'static) {}

    pub fn show_window(ctx: &Context) {
        ctx.send_viewport_cmd(ViewportCommand::Focus);
    }

    pub fn quit(ctx: &Context) {
        ctx.send_viewport_cmd(ViewportCommand::Close);
    }

    pub fn register_notifications() {}

    pub fn notify(_: String, _: String, _: impl Fn() + Send + 'static) {}
}

#[cfg(not(windows))]
pub use other::*;
