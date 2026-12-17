//! `wpe-gui --screenshot DIR`: render the UI with real library data into PNG files, without opening a
//! window, starting the engine or saving anything. Used to check the layout safely.

use std::path::Path;
use std::rc::Rc;
use std::time::Duration;

use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Platform, WindowAdapter};
use slint::{ComponentHandle, Model, PhysicalSize, Rgb8Pixel};

use crate::app::App;
use crate::settings::Settings;

struct ShotPlatform {
    window: Rc<MinimalSoftwareWindow>,
}

impl Platform for ShotPlatform {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.window.clone())
    }
}

fn settle() {
    // Let animations finish (they run on wall-clock time).
    for _ in 0..8 {
        slint::platform::update_timers_and_animations();
        std::thread::sleep(Duration::from_millis(60));
    }
    slint::platform::update_timers_and_animations();
}

fn render(window: &MinimalSoftwareWindow, size: PhysicalSize, out: &Path) {
    settle();
    window.request_redraw();
    let (w, h) = (size.width as usize, size.height as usize);
    let mut buf = vec![Rgb8Pixel::default(); w * h];
    let started = std::time::Instant::now();
    window.draw_if_needed(|r| {
        r.render(&mut buf, w);
    });
    println!("render {}x{} took {:.1} ms", w, h, started.elapsed().as_secs_f64() * 1000.0);
    let bytes: Vec<u8> = buf.iter().flat_map(|p| [p.r, p.g, p.b]).collect();
    match image::RgbImage::from_raw(size.width, size.height, bytes) {
        Some(img) => match img.save(out) {
            Ok(()) => println!("wrote {}", out.display()),
            Err(e) => eprintln!("cannot write {}: {e}", out.display()),
        },
        None => eprintln!("bad buffer"),
    }
}

pub fn run(dir: &Path, small: bool) {
    let _ = std::fs::create_dir_all(dir);
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(ShotPlatform { window: window.clone() })).expect("platform");
    let size = match std::env::var("WPE_GUI_SHOT_SIZE").ok().and_then(|v| {
        let (a, b) = v.split_once('x')?;
        Some(PhysicalSize::new(a.parse().ok()?, b.parse().ok()?))
    }) {
        Some(s) => s,
        None if small => PhysicalSize::new(900, 620),
        None => PhysicalSize::new(1240, 780),
    };

    let mut settings = Settings::load();
    settings.persist = false;
    let last = settings.last_wallpaper.clone();
    let app = App::new(settings, true);
    app.show_window();
    window.set_size(size);
    let suffix = if small { "-small" } else { "" };
    let w = app.win().expect("window");

    render(&window, size, &dir.join(format!("01-library-empty{suffix}.png")));
    let pick = if last.is_empty() { w.get_tiles().row_data(0).map(|t| t.id.to_string()).unwrap_or_default() } else { last };
    app.select(&pick);
    render(&window, size, &dir.join(format!("02-library-selected{suffix}.png")));

    app.open_customize(&pick);
    render(&window, size, &dir.join(format!("03-customize{suffix}.png")));
    let first_color = (0..w.get_prop_rows().row_count())
        .filter_map(|i| w.get_prop_rows().row_data(i))
        .find(|r| r.kind == "color")
        .map(|r| r.name.to_string());
    if let Some(name) = first_color {
        w.invoke_pick_color(name.into());
        render(&window, size, &dir.join(format!("04-color-picker{suffix}.png")));
        w.invoke_picker_cancel();
    }
    w.invoke_close_customize();

    w.set_page(1);
    render(&window, size, &dir.join(format!("05-settings{suffix}.png")));
    w.set_page(0);

    w.set_favorites_only(true);
    w.invoke_filters_changed();
    render(&window, size, &dir.join(format!("06-favorites{suffix}.png")));
    w.set_favorites_only(false);
    w.set_search("zzzz-nothing".into());
    w.invoke_filters_changed();
    render(&window, size, &dir.join(format!("07-no-match{suffix}.png")));
    w.set_search("".into());
    w.invoke_filters_changed();
    if let Some(i) = w.get_tag_options().iter().position(|t| t == crate::library::MUSIC_TAG) {
        w.set_tag_index(i as i32);
        w.invoke_filters_changed();
        render(&window, size, &dir.join(format!("10-music{suffix}.png")));
        w.set_tag_index(0);
        w.invoke_filters_changed();
    }
    app.toast("Applied: Example wallpaper", 5);
    render(&window, size, &dir.join(format!("08-toast{suffix}.png")));
    w.set_steam_missing(true);
    w.set_running(true);
    w.set_running_title("Spider-Man: Across The Spider-Verse Logo".into());
    render(&window, size, &dir.join(format!("09-running-steam-warning{suffix}.png")));
    let _ = w.hide();
}

/// `wpe-gui --dump-library`: print what the library logic derives for every wallpaper as JSON, to
/// compare against the Python version.
pub fn dump_library() {
    use crate::{library, properties};
    use serde_json::{Value, json};
    let settings = Settings::load();
    let items = library::scan();
    let by_id = library::by_id(&items);
    let mut out = serde_json::Map::new();
    for wp in &items {
        let defaults = properties::defaults(wp, &by_id);
        let editable: Vec<Value> = properties::editable(wp, &by_id)
            .iter()
            .map(|(n, d)| {
                let cond = d.get("condition").and_then(Value::as_str).unwrap_or("");
                json!([n, properties::label_of(d), properties::condition_met(cond, &defaults)])
            })
            .collect();
        out.insert(
            wp.id.clone(),
            json!({
                "title": wp.title,
                "type": wp.kind,
                "preview": wp.preview.as_ref().map(|p| p.to_string_lossy().into_owned()),
                "dependency": wp.dependency,
                "tags": wp.tags,
                "spec": properties::launch_spec(wp, &by_id, settings.property_overrides.get(&wp.id)),
                "spec_plain": properties::launch_spec(wp, &by_id, None),
                "defaults": defaults,
                "editable": editable,
                "customizable": properties::customizable(wp, &by_id),
            }),
        );
    }
    let subscribed: Vec<String> = library::subscribed_ids().into_iter().collect();
    println!("{}", json!({"items": out, "subscribed": subscribed}));
}
