//! wpe-gui: pick and apply Steam Workshop wallpapers with linux-wallpaperengine.

mod app;
mod autostart;
mod details;
mod engine;
mod library;
mod media;
mod properties;
mod screenshot;
mod settings;
mod steam;

use std::io::{Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::time::Duration;

use settings::Settings;

slint::include_modules!();

const USAGE: &str = "Usage: wpe-gui [--background]\n\n  --background   start hidden in the tray (used when starting with KDE)\n";

/// Same socket the Python version used (QLocalServer "wpe-gui-<uid>" in the temp dir), so either
/// version finds a running instance of the other.
fn socket_path() -> PathBuf {
    std::env::temp_dir().join(format!("wpe-gui-{}", unsafe { libc::getuid() }))
}

fn notify_running_instance() -> bool {
    let Ok(mut s) = UnixStream::connect(socket_path()) else { return false };
    let _ = s.set_write_timeout(Some(Duration::from_millis(300)));
    s.write_all(b"show").is_ok()
}

fn listen_for_other_instances() {
    let path = socket_path();
    let _ = std::fs::remove_file(&path);
    let Ok(listener) = UnixListener::bind(&path) else { return };
    let _ = std::thread::Builder::new().name("instance".into()).spawn(move || {
        for conn in listener.incoming().flatten() {
            let mut conn = conn;
            let _ = conn.set_read_timeout(Some(Duration::from_millis(300)));
            let mut buf = [0u8; 16];
            let _ = conn.read(&mut buf);
            app::with_app(|a| a.show_window());
        }
    });
}

/// Start the last wallpaper before any UI exists. At login this has the live wallpaper up by the time
/// the splash screen hands over to the desktop. Returns false when nothing was started.
fn restore_wallpaper_early(settings: &Settings) -> bool {
    if !settings.restore_on_login || settings.last_wallpaper.is_empty() || engine::running_background_id().is_some() {
        return false;
    }
    let items = library::scan();
    let by_id = library::by_id(&items);
    let Some(wp) = by_id.get(&settings.last_wallpaper) else { return false };
    let Some((background, props)) = properties::launch_spec(wp, &by_id, settings.property_overrides.get(&wp.id)) else {
        return false;
    };
    let web = by_id.get(&background).is_some_and(|b| b.kind == "web");
    engine::start(&background, &props, settings, web).is_ok()
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "-h" || a == "--help") {
        print!("{USAGE}");
        return;
    }
    if let Some(i) = args.iter().position(|a| a == "--screenshot") {
        let dir = args.get(i + 1).map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."));
        screenshot::run(&dir, args.iter().any(|a| a == "--small"));
        return;
    }
    if args.iter().any(|a| a == "--dump-library") {
        screenshot::dump_library();
        return;
    }
    let background = args.iter().any(|a| a == "--background");
    if let Some(unknown) = args.iter().find(|a| *a != "--background") {
        eprint!("wpe-gui: unknown argument {unknown}\n\n{USAGE}");
        std::process::exit(2);
    }

    if notify_running_instance() {
        return;
    }
    let settings = Settings::load();
    let started = background && restore_wallpaper_early(&settings);

    // The software renderer needs no GPU context: much less memory, and plenty fast for this UI.
    let renderer = std::env::var("WPE_GUI_RENDERER").unwrap_or_else(|_| "software".into());
    if let Err(e) = slint::BackendSelector::new().backend_name("winit".into()).renderer_name(renderer).select() {
        eprintln!("wpe-gui: renderer selection failed ({e}); using the default");
    }

    // Matches wpe-gui.desktop, so KDE shows the right name and icon in the task bar.
    let _ = slint::set_xdg_app_id("wpe-gui");

    let app = app::App::new(settings, false);
    listen_for_other_instances();
    app.create_tray();
    if background {
        app.restore_on_login(started);
        if !app.has_tray() {
            app.show_window();
        }
    } else {
        app.show_window();
    }
    app.start_timers();
    app.tick();
    if let Err(e) = slint::run_event_loop_until_quit() {
        eprintln!("wpe-gui: {e}");
    }
    let _ = std::fs::remove_file(socket_path());
}
