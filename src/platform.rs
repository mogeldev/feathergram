//! Windows' own encryption, notifications and tray. Elsewhere the app runs without them.

#[cfg(windows)]
pub use windows::*;

#[cfg(windows)]
mod windows {
    use std::os::windows::process::CommandExt;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::ptr::{null, null_mut};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use std::{io, slice, thread};

    use eframe::egui::{Context, ViewportCommand};
    use tauri_winrt_notification::Toast;
    use tray_icon::menu::{Menu, MenuEvent, MenuItem};
    use tray_icon::{
        Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent,
    };
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Media::Audio::{PlaySoundW, SND_ASYNC, SND_MEMORY, SND_NODEFAULT};
    use windows_sys::Win32::Security::Cryptography::{
        CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
    };
    use windows_sys::Win32::System::Registry::{
        HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_SZ, RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW,
    };
    use windows_sys::Win32::System::Threading::CreateMutexW;

    const APP_ID: &str = "TgClient";

    use crate::voice::Sound;

    /// Starts the app in the tray.
    pub const HIDDEN: &str = "--hidden";
    const AUTOSTART: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
    /// Also in installer/feathergram.iss, which cleans it up.
    const AUTOSTART_NAME: &str = "Feathergram";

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

    /// For when there is no window to say it in.
    pub fn alert(text: &str) {
        rfd::MessageDialog::new()
            .set_title("Feathergram")
            .set_description(text)
            .show();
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

    /// Takes a "Quit" back, closing the window hides it again.
    pub fn stay() {
        QUIT.store(false, Ordering::Relaxed);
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
        let name = wide("Feathergram");
        // SAFETY: the name is zero-terminated. Windows drops the mutex when the app ends.
        unsafe { CreateMutexW(null(), 0, name.as_ptr()) };
    }

    /// Zero-terminated, as Windows wants it.
    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain([0]).collect()
    }

    fn set_registry(key: &str, name: &str, value: &str) {
        let (key, name, value) = (wide(key), wide(name), wide(value));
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

    /// Without this Windows would silently drop our notifications.
    pub fn register_notifications() {
        let key = format!("Software\\Classes\\AppUserModelId\\{APP_ID}");
        set_registry(&key, "DisplayName", "Feathergram");
    }

    pub fn starts_with_windows() -> bool {
        let (key, name) = (wide(AUTOSTART), wide(AUTOSTART_NAME));
        // SAFETY: the strings are zero-terminated, and nothing is written without a buffer.
        let result = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                key.as_ptr(),
                name.as_ptr(),
                RRF_RT_REG_SZ,
                null_mut(),
                null_mut(),
                null_mut(),
            )
        };
        result == 0
    }

    pub fn start_with_windows(on: bool) -> io::Result<()> {
        if on {
            let exe = std::env::current_exe()?;
            let command = format!("\"{}\" {HIDDEN}", exe.display());
            set_registry(AUTOSTART, AUTOSTART_NAME, &command);
        } else {
            let (key, name) = (wide(AUTOSTART), wide(AUTOSTART_NAME));
            // SAFETY: both strings are zero-terminated and outlive the call.
            unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr()) };
        }
        Ok(())
    }

    /// Windows reads from here while it plays.
    static SOUND: Mutex<Vec<u8>> = Mutex::new(Vec::new());

    // shortcut: from the start and without pausing, needs a real audio library for more
    pub fn play_sound(new: Sound) {
        stop_sound();
        let mut sound = SOUND.lock().unwrap();
        *sound = new.into_wav();
        // SAFETY: a `Sound` is a complete WAV file, and the buffer stays until the sound is stopped.
        unsafe {
            PlaySoundW(
                sound.as_ptr().cast(),
                null_mut(),
                SND_MEMORY | SND_ASYNC | SND_NODEFAULT,
            );
        }
    }

    pub fn stop_sound() {
        // SAFETY: waits until Windows no longer uses the buffer, only then it is freed.
        unsafe { PlaySoundW(null(), null_mut(), 0) };
        *SOUND.lock().unwrap() = Vec::new();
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

    use crate::voice::Sound;

    pub fn protect(bytes: &[u8]) -> io::Result<Vec<u8>> {
        Ok(bytes.to_vec())
    }

    pub fn unprotect(bytes: &[u8]) -> io::Result<Vec<u8>> {
        Ok(bytes.to_vec())
    }

    pub fn alert(text: &str) {
        eprintln!("{text}");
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

    pub fn stay() {}

    pub fn register_notifications() {}

    pub fn play_sound(sound: Sound) {
        drop(sound.into_wav());
    }

    pub fn stop_sound() {}

    pub fn notify(_: String, _: String, _: impl Fn() + Send + 'static) {}
}

#[cfg(not(windows))]
pub use other::*;
