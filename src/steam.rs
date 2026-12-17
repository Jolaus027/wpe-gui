//! The Steam client: only it can download Workshop subscriptions, so the Workshop opens inside it.

use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};

pub const WORKSHOP_HOME: &str = "steam://url/SteamWorkshopPage/431960";

pub fn item_url(workshop_id: &str) -> String {
    format!("steam://url/CommunityFilePage/{workshop_id}")
}

pub fn is_running() -> bool {
    use std::os::unix::fs::MetadataExt;
    let me = unsafe { libc::getuid() };
    let Ok(entries) = std::fs::read_dir("/proc") else { return false };
    entries.flatten().any(|e| {
        e.file_name().to_str().is_some_and(|n| n.bytes().all(|b| b.is_ascii_digit()))
            && e.metadata().is_ok_and(|m| m.uid() == me)
            && std::fs::read_to_string(e.path().join("comm")).is_ok_and(|c| c.trim() == "steam")
    })
}

fn detached(program: &str, args: &[&str]) {
    let mut c = Command::new(program);
    c.args(args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    unsafe {
        c.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    if let Ok(child) = c.spawn() {
        std::thread::spawn(move || {
            let mut child = child;
            let _ = child.wait();
        });
    }
}

/// Start the Steam client minimized to the tray.
pub fn start() {
    detached("steam", &["-silent"]);
}

/// Open a steam:// page in the Steam client (it starts Steam if needed).
pub fn open(url: &str) {
    detached("steam", &[url]);
}

/// Open a file or folder with the desktop's default application.
pub fn open_with_desktop(target: &str) {
    detached("xdg-open", &[target]);
}
