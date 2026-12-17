//! "Start with KDE": an XDG autostart entry that launches the app hidden in the tray.

use std::path::PathBuf;

use crate::settings::home;

pub fn autostart_file() -> PathBuf {
    home().join(".config/autostart/wpe-gui.desktop")
}

pub fn is_enabled() -> bool {
    autostart_file().is_file()
}

pub fn desktop_entry(exe: &str, args: &str) -> String {
    format!(
        "[Desktop Entry]\nType=Application\nName=Wallpaper Engine (Linux)\nExec={exe}{args}\nIcon=wpe-gui\n\
         Terminal=false\nX-KDE-autostart-after=panel\n"
    )
}

pub fn set_enabled(enabled: bool) {
    let file = autostart_file();
    if !enabled {
        let _ = std::fs::remove_file(file);
        return;
    }
    let exe = std::env::current_exe().map(|p| p.to_string_lossy().into_owned()).unwrap_or_else(|_| "wpe-gui".into());
    if let Some(dir) = file.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(file, desktop_entry(&exe, " --background"));
}
