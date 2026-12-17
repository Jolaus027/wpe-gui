//! The application controller: owns the state, the (optional) main window and the tray icon.
//! The window is created when it is opened and dropped when it is closed to the tray, so the app
//! costs almost nothing while it only watches the wallpaper in the background.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use serde_json::{Value, json};
use slint::{ComponentHandle, Image, Model, ModelRc, SharedString, Timer, TimerMode, VecModel};

use crate::details::WorkshopDetails;
use crate::library::{self, ById, Wallpaper};
use crate::media::{self, PreviewPlayer, Worker};
use crate::settings::Settings;
use crate::{autostart, engine, steam};
use crate::{Details, MainWindow, PropRow, Tile, Tray};

const REFRESH: Duration = Duration::from_secs(3);
const MAX_HEADER_LENGTH: usize = 60; // longer "text" properties are author notes and credits, not headers
const SCALING: [&str; 4] = ["default", "fill", "fit", "stretch"];
const CLAMP: [&str; 3] = ["clamp", "border", "repeat"];

thread_local! {
    static APP: RefCell<Option<Rc<App>>> = const { RefCell::new(None) };
}

/// Run `f` with the application on the UI thread (from any thread).
pub fn with_app(f: impl FnOnce(&Rc<App>) + Send + 'static) {
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(app) = APP.with(|a| a.borrow().clone()) {
            f(&app);
        }
    });
}

/// Name of the row that sets the wallpaper's size; not a property of the wallpaper itself.
const SIZE_ROW: &str = "wpe-gui:size";

struct Customize {
    wp_id: String,
    defaults: BTreeMap<String, String>,
    overrides: BTreeMap<String, String>,
    /// (name, definition, kind, title) of every editable row in the author's order
    rows: Vec<(String, Value, String, String)>,
    shown: Vec<String>,
    picking: Option<String>,
}

pub struct App {
    pub settings: RefCell<Settings>,
    items: RefCell<Vec<Wallpaper>>,
    by_id: RefCell<ById>,
    signature: RefCell<Option<Vec<(String, Option<i128>)>>>,
    pending: RefCell<Vec<(String, String)>>,
    details: WorkshopDetails,
    window: RefCell<Option<MainWindow>>,
    tray: RefCell<Option<Tray>>,
    tiles: Rc<VecModel<Tile>>,
    tile_previews: RefCell<Vec<Option<PathBuf>>>,
    thumbs: RefCell<HashMap<PathBuf, Image>>,
    thumbs_queued: RefCell<HashSet<PathBuf>>,
    type_values: RefCell<Vec<String>>,
    tag_values: RefCell<Vec<String>>,
    selected: RefCell<String>,
    running_id: RefCell<Option<String>>,
    expect_running: Cell<bool>,
    preview: RefCell<Option<(Option<PathBuf>, Option<PreviewPlayer>)>>,
    preview_generation: Cell<u64>,
    customize: RefCell<Option<Customize>>,
    worker: Worker,
    tick_timer: Timer,
    toast_timer: Timer,
    reapply_timer: Timer,
    restart_timer: Timer,
    /// Screenshot/test mode: no engine, no tray, synchronous thumbnails, nothing saved.
    pub offline: bool,
}

impl App {
    pub fn new(settings: Settings, offline: bool) -> Rc<App> {
        let app = Rc::new(App {
            settings: RefCell::new(settings),
            items: RefCell::default(),
            by_id: RefCell::default(),
            signature: RefCell::default(),
            pending: RefCell::default(),
            details: WorkshopDetails::load(),
            window: RefCell::default(),
            tray: RefCell::default(),
            tiles: Rc::new(VecModel::default()),
            tile_previews: RefCell::default(),
            thumbs: RefCell::default(),
            thumbs_queued: RefCell::default(),
            type_values: RefCell::default(),
            tag_values: RefCell::default(),
            selected: RefCell::default(),
            running_id: RefCell::default(),
            expect_running: Cell::new(false),
            preview: RefCell::default(),
            preview_generation: Cell::new(0),
            customize: RefCell::default(),
            worker: Worker::new("thumbnails"),
            tick_timer: Timer::default(),
            toast_timer: Timer::default(),
            reapply_timer: Timer::default(),
            restart_timer: Timer::default(),
            offline,
        });
        APP.with(|a| *a.borrow_mut() = Some(app.clone()));
        app
    }

    // ───────────────────────────── lifecycle ─────────────────────────────

    pub fn start_timers(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        self.tick_timer.start(TimerMode::Repeated, REFRESH, move || {
            if let Some(app) = weak.upgrade() {
                app.tick();
            }
        });
    }

    pub fn create_tray(self: &Rc<Self>) {
        let Ok(tray) = Tray::new() else {
            eprintln!("wpe-gui: no system tray available");
            return;
        };
        let w = Rc::downgrade(self);
        tray.on_open(move || if let Some(a) = w.upgrade() { a.show_window() });
        let w = Rc::downgrade(self);
        tray.on_toggle(move || {
            if let Some(a) = w.upgrade() {
                if a.window_visible() { a.close_window() } else { a.show_window() }
            }
        });
        let w = Rc::downgrade(self);
        tray.on_start_last(move || {
            if let Some(a) = w.upgrade() {
                let last = a.settings.borrow().last_wallpaper.clone();
                a.apply(&last);
            }
        });
        let w = Rc::downgrade(self);
        tray.on_stop(move || if let Some(a) = w.upgrade() { a.stop() });
        tray.on_quit(|| {
            let _ = slint::quit_event_loop();
        });
        *self.tray.borrow_mut() = Some(tray);
    }

    pub fn has_tray(&self) -> bool {
        self.tray.borrow().is_some()
    }

    fn window_visible(&self) -> bool {
        self.window.borrow().as_ref().is_some_and(|w| w.window().is_visible())
    }

    /// Open (creating it if needed) and raise the main window.
    pub fn show_window(self: &Rc<Self>) {
        if self.window.borrow().is_none() {
            match MainWindow::new() {
                Ok(win) => {
                    self.wire(&win);
                    *self.window.borrow_mut() = Some(win);
                    self.fill_settings();
                    *self.signature.borrow_mut() = None;
                    self.rescan();
                    self.update_status();
                    if !self.offline {
                        win_steam_check(self);
                    }
                }
                Err(e) => {
                    eprintln!("wpe-gui: cannot create the window: {e}");
                    return;
                }
            }
        }
        let guard = self.window.borrow();
        let win = guard.as_ref().unwrap();
        let _ = win.show();
        if !self.offline {
            use slint::winit_030::WinitWindowAccessor;
            win.window().with_winit_window(|w| {
                w.set_minimized(false);
                w.focus_window();
            });
        }
    }

    /// Close the window: to the tray (dropping it to free its memory), or quit.
    fn close_window(self: &Rc<Self>) {
        if self.has_tray() && self.settings.borrow().close_to_tray {
            if let Some(w) = self.window.borrow().as_ref() {
                let _ = w.hide();
            }
            // Drop the window after this event is handled; it frees the renderer and thumbnails.
            let weak = Rc::downgrade(self);
            Timer::single_shot(Duration::from_millis(50), move || {
                if let Some(app) = weak.upgrade()
                    && !app.window_visible()
                {
                    app.release_window();
                }
            });
        } else {
            let _ = slint::quit_event_loop();
        }
    }

    fn release_window(&self) {
        *self.preview.borrow_mut() = None;
        *self.customize.borrow_mut() = None;
        self.tiles.set_vec(Vec::new());
        self.tile_previews.borrow_mut().clear();
        self.thumbs.borrow_mut().clear();
        self.thumbs_queued.borrow_mut().clear();
        let win = self.window.borrow_mut().take();
        drop(win);
    }

    fn win(&self) -> Option<MainWindow> {
        self.window.borrow().as_ref().map(|w| w.clone_strong())
    }

    pub fn window_handle(&self) -> Option<MainWindow> {
        self.win()
    }

    // ───────────────────────────── wiring ─────────────────────────────

    fn wire(self: &Rc<Self>, win: &MainWindow) {
        macro_rules! on {
            ($method:ident, |$app:ident $(, $arg:ident)*| $body:expr) => {{
                let weak = Rc::downgrade(self);
                win.$method(move |$($arg),*| {
                    if let Some($app) = weak.upgrade() {
                        $body
                    }
                });
            }};
        }
        win.set_tiles(ModelRc::from(self.tiles.clone()));
        let weak = Rc::downgrade(self);
        win.window().on_close_requested(move || {
            if let Some(app) = weak.upgrade() {
                app.close_window();
            }
            slint::CloseRequestResponse::KeepWindowShown
        });
        on!(on_select, |app, id| app.select(&id));
        on!(on_apply, |app, id| app.apply(&id));
        on!(on_customize, |app, id| app.open_customize(&id));
        on!(on_toggle_favorite, |app, id| app.toggle_favorite(&id));
        on!(on_open_workshop, |_app, id| steam::open(&steam::item_url(&id)));
        on!(on_open_folder, |app, id| {
            if let Some(wp) = app.by_id.borrow().get(id.as_str()) {
                steam::open_with_desktop(&wp.folder.to_string_lossy());
            }
        });
        on!(on_copy_id, |app, id| app.copy_text(&id));
        on!(on_remove, |app, id| app.remove(&id));
        on!(on_get_base, |app| {
            let dep = app.by_id.borrow().get(app.selected.borrow().as_str()).and_then(|w| w.dependency.clone());
            if let Some(dep) = dep {
                steam::open(&steam::item_url(&dep));
            }
        });
        on!(on_stop, |app| app.stop());
        on!(on_browse_workshop, |app| {
            if app.settings.borrow().auto_start_steam || steam::is_running() {
                steam::open(steam::WORKSHOP_HOME);
            } else {
                app.toast("Steam isn't running. Start it to browse the Workshop (or turn on auto-start in Settings).", 8);
            }
        });
        on!(on_start_steam, |app| {
            steam::start();
            app.toast("Starting Steam…", 4);
        });
        on!(on_filters_changed, |app| app.apply_filter());
        on!(on_setting_changed, |app, key| app.setting_changed(&key));
        on!(on_close_customize, |app| app.close_customize());
        on!(on_reset_properties, |app| app.reset_properties());
        on!(on_property_set, |app, name, value| app.property_set(&name, &value));
        on!(on_pick_color, |app, name| app.open_picker(&name));
        on!(on_picker_hex_entered, |app, text| app.picker_hex(&text));
        on!(on_picker_hsv_changed, |app| app.picker_hsv_changed());
        on!(on_picker_accept, |app, color| app.picker_accept(color));
        on!(on_picker_cancel, |app| {
            if let Some(w) = app.win() {
                w.set_picker_open(false);
            }
        });
        let weak = Rc::downgrade(self);
        win.on_slider_text(move |name, v| {
            weak.upgrade().map(|app| app.slider_text(&name, v)).unwrap_or_default().into()
        });
    }

    // ───────────────────────────── status ─────────────────────────────

    pub fn toast(&self, text: &str, seconds: u64) {
        let Some(w) = self.win() else { return };
        w.set_toast(text.into());
        w.set_toast_visible(true);
        let weak = self.window.borrow().as_ref().map(|w| w.as_weak());
        self.toast_timer.start(TimerMode::SingleShot, Duration::from_secs(seconds), move || {
            if let Some(w) = weak.as_ref().and_then(|w| w.upgrade()) {
                w.set_toast_visible(false);
            }
        });
    }

    fn copy_text(&self, text: &str) {
        use std::io::Write;
        let copied = std::env::var_os("WAYLAND_DISPLAY").is_some()
            && std::process::Command::new("wl-copy")
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .ok()
                .and_then(|mut c| {
                    let ok = c.stdin.take()?.write_all(text.as_bytes()).is_ok();
                    let _ = c.wait();
                    ok.then_some(())
                })
                .is_some();
        if !copied && let Some(w) = self.win() {
            w.invoke_copy_to_clipboard(text.into());
        }
        self.toast(&format!("Copied {text}"), 3);
    }

    /// Periodic refresh: library changes, Steam, and which wallpaper runs.
    pub fn tick(self: &Rc<Self>) {
        if self.window.borrow().is_some() {
            self.rescan();
            if let Some(w) = self.win() {
                w.set_steam_missing(!steam::is_running());
            }
        }
        self.update_status();
    }

    fn update_status(self: &Rc<Self>) {
        let background_id = if self.offline { None } else { engine::running_background_id() };
        if self.items.borrow().is_empty() && background_id.is_some() {
            self.load_items(); // the tray needs titles even before the window was opened
        }
        let shown = self.displayed_running(background_id.as_deref());
        let title = shown.as_ref().map(|w| w.title.clone()).or_else(|| background_id.clone());
        let shown_id = shown.map(|w| w.id);
        if *self.running_id.borrow() != shown_id {
            *self.running_id.borrow_mut() = shown_id.clone();
            self.refresh_tiles_running();
            self.refresh_details();
        }
        if let Some(w) = self.win() {
            w.set_running(title.is_some());
            w.set_running_title(title.clone().unwrap_or_default().into());
        }
        if let Some(t) = self.tray.borrow().as_ref() {
            t.set_status(title.as_ref().map(|t| format!("Running: {t}")).unwrap_or("No wallpaper running".into()).into());
            t.set_running(background_id.is_some());
            t.set_can_start(!self.settings.borrow().last_wallpaper.is_empty());
        }
        if background_id.is_none() && self.expect_running.get() {
            self.expect_running.set(false);
            let log = engine::log_path();
            self.toast(&format!("The wallpaper engine stopped unexpectedly. Log: {}", log.display()), 15);
        }
    }

    /// Map the running background id back to what the user applied (a preset shows as its base).
    fn displayed_running(&self, background_id: Option<&str>) -> Option<Wallpaper> {
        let background_id = background_id?;
        let by_id = self.by_id.borrow();
        let last = by_id.get(&self.settings.borrow().last_wallpaper);
        if let Some(last) = last
            && library::launch_spec(last, &by_id, None).is_some_and(|(b, _)| b == background_id)
        {
            return Some(last.clone());
        }
        by_id.get(background_id).cloned()
    }

    // ───────────────────────────── library ─────────────────────────────

    fn load_items(&self) {
        let items = library::scan();
        *self.by_id.borrow_mut() = library::by_id(&items);
        *self.items.borrow_mut() = items;
    }

    pub fn rescan(self: &Rc<Self>) {
        let sig = library::signature();
        if self.signature.borrow().as_ref() == Some(&sig) {
            return;
        }
        *self.signature.borrow_mut() = Some(sig);
        self.load_items();
        let subscribed = library::subscribed_ids();
        let pending: Vec<(String, String)> = {
            let by_id = self.by_id.borrow();
            subscribed
                .into_iter()
                .filter(|id| !by_id.contains_key(id))
                .map(|id| {
                    let title = self.details.title(&id).unwrap_or_else(|| format!("Workshop item {id}"));
                    (id, title)
                })
                .collect()
        };
        let ids: Vec<String> = pending.iter().map(|(id, _)| id.clone()).collect();
        *self.pending.borrow_mut() = pending;
        if !self.offline {
            self.details.request(&ids, || {
                with_app(|app| {
                    *app.signature.borrow_mut() = None; // titles/previews arrived: rebuild the pending tiles
                    app.rescan();
                })
            });
        }
        if !self.offline {
            let keep: Vec<PathBuf> = self.items.borrow().iter().filter_map(|w| w.preview.clone()).collect();
            let mut keep = keep;
            keep.extend(self.pending.borrow().iter().filter_map(|(id, _)| self.details.preview(id)));
            self.worker.run(move || media::prune_thumbnails(&keep));
        }
        self.refill_filters();
        let selected = self.selected.borrow().clone();
        if !selected.is_empty() && !self.by_id.borrow().contains_key(&selected) {
            self.selected.borrow_mut().clear();
        }
        self.refresh_details();
    }

    fn effective_type(&self, wp: &Wallpaper) -> String {
        wp.dependency
            .as_ref()
            .and_then(|d| self.by_id.borrow().get(d).map(|b| b.kind.clone()))
            .unwrap_or_else(|| wp.kind.clone())
    }

    fn refill_filters(self: &Rc<Self>) {
        let Some(w) = self.win() else { return };
        let items = self.items.borrow();
        let mut types: Vec<String> = items.iter().flat_map(|wp| [wp.kind.clone(), self.effective_type(wp)]).collect();
        types.sort();
        types.dedup();
        let mut tags: Vec<String> = items.iter().flat_map(|wp| wp.tags.clone()).collect();
        tags.sort_by_key(|t| t.to_lowercase());
        tags.dedup();
        drop(items);
        let capitalize = |s: &str| {
            let mut c = s.chars();
            c.next().map(|f| f.to_uppercase().collect::<String>() + &c.as_str().to_lowercase()).unwrap_or_default()
        };
        for (values_cell, values, first, is_type) in
            [(&self.type_values, types, "All types", true), (&self.tag_values, tags, "All tags", false)]
        {
            let index = if is_type { w.get_type_index() } else { w.get_tag_index() };
            let current = values_cell.borrow().get((index as usize).wrapping_sub(1)).cloned();
            let mut labels: Vec<SharedString> = vec![first.into()];
            labels.extend(values.iter().map(|v| SharedString::from(if is_type { capitalize(v) } else { v.clone() })));
            let new_index = current.and_then(|c| values.iter().position(|v| *v == c)).map(|i| i as i32 + 1).unwrap_or(0);
            *values_cell.borrow_mut() = values;
            let model = ModelRc::new(VecModel::from(labels));
            if is_type {
                w.set_type_options(model);
                w.set_type_index(new_index);
            } else {
                w.set_tag_options(model);
                w.set_tag_index(new_index);
            }
        }
        self.apply_filter();
    }

    fn filter_state(&self, w: &MainWindow) -> (bool, String, Option<String>, Option<String>) {
        let ty = self.type_values.borrow().get((w.get_type_index() as usize).wrapping_sub(1)).cloned();
        let tag = self.tag_values.borrow().get((w.get_tag_index() as usize).wrapping_sub(1)).cloned();
        (w.get_favorites_only(), w.get_search().trim().to_lowercase(), ty, tag)
    }

    fn matches(&self, wp: &Wallpaper, bases: &HashSet<String>, f: &(bool, String, Option<String>, Option<String>)) -> bool {
        let s = self.settings.borrow();
        if !s.show_preset_bases && bases.contains(&wp.id) {
            return false;
        }
        if f.0 && !s.is_favorite(&wp.id) {
            return false;
        }
        if !f.1.is_empty() {
            let hay = std::iter::once(wp.title.as_str())
                .chain(std::iter::once(wp.id.as_str()))
                .chain(wp.tags.iter().map(String::as_str))
                .collect::<Vec<_>>()
                .join(" ")
                .to_lowercase();
            if !hay.contains(&f.1) {
                return false;
            }
        }
        if let Some(t) = &f.2
            && *t != wp.kind
            && *t != self.effective_type(wp)
        {
            return false;
        }
        f.3.as_ref().is_none_or(|t| wp.tags.contains(t))
    }

    /// Rebuild the visible tiles from the items and the current filters.
    pub fn apply_filter(self: &Rc<Self>) {
        let Some(w) = self.win() else { return };
        let f = self.filter_state(&w);
        let items = self.items.borrow();
        // Bases only exist to run presets; they are hidden unless the user opts in (Settings).
        let bases: HashSet<String> = items.iter().filter_map(|w| w.dependency.clone()).collect();
        let mut tiles = Vec::new();
        let mut previews = Vec::new();
        for wp in items.iter().filter(|wp| self.matches(wp, &bases, &f)) {
            previews.push(wp.preview.clone());
            tiles.push(self.tile_for(wp));
        }
        let pending_ok = !f.0 && f.2.is_none() && f.3.is_none();
        let pending = self.pending.borrow();
        for (id, title) in pending.iter() {
            if pending_ok && (f.1.is_empty() || format!("{title} {id}").to_lowercase().contains(&f.1)) {
                let preview = self.details.preview(id);
                tiles.push(Tile {
                    id: id.into(),
                    title: title.into(),
                    thumb: self.thumb(preview.as_ref()),
                    pending: true,
                    tip: format!("{title}\n{id}\nSubscribed. Waiting for Steam to download it.").into(),
                    ..Default::default()
                });
                previews.push(preview);
            }
        }
        let total = items.len() + pending.len();
        w.set_count_text(format!("{} / {}", tiles.len(), total).into());
        w.set_empty_text(
            if total == 0 {
                "No Workshop wallpapers found.\nSubscribe to some in the Steam Workshop (button at the top right)."
            } else {
                "Nothing matches the filters."
            }
            .into(),
        );
        drop(items);
        drop(pending);
        *self.tile_previews.borrow_mut() = previews;
        self.tiles.set_vec(tiles);
    }

    fn missing_base(&self, wp: &Wallpaper) -> bool {
        wp.dependency.as_ref().is_some_and(|d| !self.by_id.borrow().contains_key(d))
    }

    fn can_customize(&self, wp: &Wallpaper, by_id: &ById) -> bool {
        library::launch_spec(wp, by_id, None).is_some()
            && wp.kind != "application"
            && (engine::can_resize() || library::customizable(wp, by_id))
    }

    fn tile_for(self: &Rc<Self>, wp: &Wallpaper) -> Tile {
        let by_id = self.by_id.borrow();
        let spec = library::launch_spec(wp, &by_id, None);
        let mut tip = format!("{}\n{} · {}", wp.title, wp.id, wp.kind);
        if !wp.tags.is_empty() {
            tip += &format!("\nTags: {}", wp.tags.join(", "));
        }
        let warning = self.missing_base(wp);
        if warning {
            tip += &format!("\n⚠ Needs base wallpaper {}, which is not installed.", wp.dependency.as_deref().unwrap_or(""));
        }
        Tile {
            id: wp.id.as_str().into(),
            title: wp.title.as_str().into(),
            thumb: self.thumb(wp.preview.as_ref()),
            favorite: self.settings.borrow().is_favorite(&wp.id),
            running: self.running_id.borrow().as_deref() == Some(wp.id.as_str()),
            pending: false,
            warning,
            can_apply: spec.is_some() && wp.kind != "application",
            can_customize: self.can_customize(wp, &by_id),
            tip: tip.into(),
        }
    }

    /// The thumbnail if it's loaded; otherwise queue it and return an empty image for now.
    fn thumb(self: &Rc<Self>, path: Option<&PathBuf>) -> Image {
        let Some(path) = path else { return Image::default() };
        if let Some(img) = self.thumbs.borrow().get(path) {
            return img.clone();
        }
        if self.offline {
            let img = media::thumbnail(path).map(Image::from_rgb8).unwrap_or_default();
            self.thumbs.borrow_mut().insert(path.clone(), img.clone());
            return img;
        }
        if self.thumbs_queued.borrow_mut().insert(path.clone()) {
            let path = path.clone();
            self.worker.run(move || {
                let pixels = media::thumbnail(&path);
                with_app(move |app| app.thumb_ready(path, pixels));
            });
        }
        Image::default()
    }

    fn thumb_ready(&self, path: PathBuf, pixels: Option<media::Pixels>) {
        if self.window.borrow().is_none() {
            return; // the window was closed meanwhile
        }
        let img = pixels.map(Image::from_rgb8).unwrap_or_default();
        self.thumbs.borrow_mut().insert(path.clone(), img.clone());
        let previews = self.tile_previews.borrow();
        for (i, p) in previews.iter().enumerate() {
            if p.as_ref() == Some(&path)
                && let Some(mut t) = self.tiles.row_data(i)
            {
                t.thumb = img.clone();
                self.tiles.set_row_data(i, t);
            }
        }
    }

    fn refresh_tiles_running(&self) {
        let running = self.running_id.borrow().clone();
        for i in 0..self.tiles.row_count() {
            if let Some(mut t) = self.tiles.row_data(i) {
                let r = running.as_deref() == Some(t.id.as_str());
                if t.running != r {
                    t.running = r;
                    self.tiles.set_row_data(i, t);
                }
            }
        }
    }

    fn toggle_favorite(self: &Rc<Self>, id: &str) {
        self.settings.borrow_mut().toggle_favorite(id);
        let fav = self.settings.borrow().is_favorite(id);
        if let Some(w) = self.win() {
            if w.get_favorites_only() {
                self.apply_filter();
            } else {
                for i in 0..self.tiles.row_count() {
                    if let Some(mut t) = self.tiles.row_data(i)
                        && t.id == id
                    {
                        t.favorite = fav;
                        self.tiles.set_row_data(i, t);
                    }
                }
            }
        }
        self.refresh_details();
    }

    fn remove(&self, id: &str) {
        // Deleting the folder alone is pointless: Steam re-downloads subscribed items. Unsubscribing
        // on the item's page makes Steam delete it, and the periodic rescan then drops it here.
        let items = self.items.borrow();
        let Some(wp) = items.iter().find(|w| w.id == id) else { return };
        steam::open(&steam::item_url(id));
        let dependents: Vec<&str> =
            items.iter().filter(|p| p.dependency.as_deref() == Some(id)).map(|p| p.title.as_str()).collect();
        let mut msg = format!(
            "Press \"Unsubscribe\" on the page Steam just opened to remove \"{}\". It disappears from the Library once Steam deletes it.",
            wp.title
        );
        if !dependents.is_empty() {
            msg += &format!(" Warning: these presets need it and will stop working: {}.", dependents.join(", "));
        }
        drop(items);
        self.toast(&msg, 10);
    }

    // ───────────────────────────── selection & details ─────────────────────────────

    pub fn select(self: &Rc<Self>, id: &str) {
        *self.selected.borrow_mut() = id.to_string();
        self.refresh_details();
    }

    fn refresh_details(self: &Rc<Self>) {
        let Some(w) = self.win() else { return };
        let selected = self.selected.borrow().clone();
        w.set_selected_id(selected.as_str().into());
        let by_id = self.by_id.borrow();
        let Some(wp) = by_id.get(&selected).cloned() else {
            w.set_has_details(false);
            *self.preview.borrow_mut() = None;
            w.set_preview(Image::default());
            return;
        };
        let spec = library::launch_spec(&wp, &by_id, None);
        let mut lines = vec![library::type_info(&wp.kind)];
        if let Some(dep) = &wp.dependency {
            match by_id.get(dep) {
                Some(base) => {
                    lines.push(format!("Base: {} ({})", base.title, base.kind));
                    lines.push(library::type_info(&base.kind));
                }
                None => lines.push(format!(
                    "⚠ Its base wallpaper {dep} is not installed, so it can't run. Get it from the Workshop; \
                     Apply works once Steam has downloaded it."
                )),
            }
        }
        if let Some(info) = library::music_info(wp.dependency.as_ref().and_then(|d| by_id.get(d)).unwrap_or(&wp)) {
            lines.push(info.into());
        }
        if !wp.tags.is_empty() {
            lines.push(format!("Tags: {}", wp.tags.join(", ")));
        }
        let changed = {
            let s = self.settings.borrow();
            s.property_overrides.get(&wp.id).map_or(0, |o| o.len()) + s.sizes.contains_key(&wp.id) as usize
        };
        let kind = if wp.kind == "preset" {
            wp.dependency.as_ref().and_then(|d| by_id.get(d)).map_or("Preset".to_string(), |b| format!("Preset · {}", b.kind))
        } else {
            wp.kind.clone()
        };
        let mut kind_label = kind.clone();
        if let Some(first) = kind_label.get_mut(0..1) {
            first.make_ascii_uppercase();
        }
        w.set_details(Details {
            id: wp.id.as_str().into(),
            title: wp.title.as_str().into(),
            kind: kind_label.into(),
            info: lines.join("\n\n").into(),
            can_apply: spec.is_some() && wp.kind != "application",
            apply_tip: if spec.is_none() {
                "This preset's base wallpaper is not installed. Use the button below to get it."
            } else if wp.kind == "application" {
                "Linux can't run Windows application wallpapers."
            } else {
                ""
            }
            .into(),
            can_customize: self.can_customize(&wp, &by_id),
            customized: if changed > 0 {
                format!("{changed} changed").into()
            } else {
                SharedString::default()
            },
            missing_base: spec.is_none(),
            favorite: self.settings.borrow().is_favorite(&wp.id),
            running: self.running_id.borrow().as_deref() == Some(wp.id.as_str()),
        });
        w.set_has_details(true);
        drop(by_id);
        self.show_preview(wp.preview.clone());
    }

    fn show_preview(self: &Rc<Self>, path: Option<PathBuf>) {
        if self.preview.borrow().as_ref().is_some_and(|(p, _)| *p == path) {
            return;
        }
        *self.preview.borrow_mut() = None; // stops the previous animation
        let Some(w) = self.win() else { return };
        w.set_preview(Image::default());
        let Some(file) = path.clone() else {
            *self.preview.borrow_mut() = Some((None, None));
            return;
        };
        let generation = self.preview_generation.get() + 1;
        self.preview_generation.set(generation);
        if self.offline {
            // Screenshot mode: show the first frame synchronously.
            let (tx, rx) = std::sync::mpsc::channel();
            let player = PreviewPlayer::start(file, move |px| {
                let _ = tx.send(px);
            });
            if let Ok(px) = rx.recv_timeout(Duration::from_secs(10)) {
                w.set_preview(Image::from_rgb8(px));
            }
            drop(player);
            *self.preview.borrow_mut() = Some((path, None));
            return;
        }
        let player = PreviewPlayer::start(file, move |px| {
            with_app(move |app| {
                if app.preview_generation.get() == generation
                    && let Some(w) = app.win()
                {
                    w.set_preview(Image::from_rgb8(px));
                }
            });
        });
        *self.preview.borrow_mut() = Some((path, Some(player)));
    }

    // ───────────────────────────── engine ─────────────────────────────

    pub fn apply(self: &Rc<Self>, id: &str) {
        if self.items.borrow().is_empty() {
            self.load_items();
        }
        let spec = {
            let by_id = self.by_id.borrow();
            by_id.get(id).and_then(|wp| {
                let s = self.settings.borrow();
                library::launch_spec(wp, &by_id, s.property_overrides.get(id))
                    .map(|spec| {
                        let web = by_id.get(&spec.0).is_some_and(|b| b.kind == "web");
                        (spec, wp.title.clone(), web)
                    })
            })
        };
        let Some(((background, props), title, web)) = spec else {
            self.toast(&format!("Cannot apply {id}: not downloaded or its base is missing."), 6);
            return;
        };
        if self.offline {
            return;
        }
        {
            let mut s = self.settings.borrow_mut();
            s.last_wallpaper = id.to_string();
            s.save();
        }
        let result = engine::start(&background, &props, &self.settings.borrow(), web);
        match result {
            Ok(()) => {
                self.toast(&format!("Applied: {title}"), 5);
                self.expect_running.set(true);
                self.update_status();
            }
            Err(e) => self.toast(&format!("Failed to start linux-wallpaperengine: {e}"), 10),
        }
    }

    /// Restart the running wallpaper so changed options take effect.
    fn reapply(self: &Rc<Self>) {
        let last = self.settings.borrow().last_wallpaper.clone();
        if engine::running_background_id().is_some() && self.by_id.borrow().contains_key(&last) {
            self.apply(&last);
        }
    }

    pub fn stop(self: &Rc<Self>) {
        if self.offline {
            return;
        }
        self.expect_running.set(false);
        let stopped = engine::stop();
        self.toast(if stopped { "Wallpaper stopped." } else { "No wallpaper was running." }, 4);
        self.update_status();
    }

    /// At login: watch a wallpaper that main() already started, or start it now.
    pub fn restore_on_login(self: &Rc<Self>, already_started: bool) {
        if already_started {
            self.expect_running.set(true);
            return;
        }
        let s = self.settings.borrow();
        let wanted = s.restore_on_login && !s.last_wallpaper.is_empty();
        let last = s.last_wallpaper.clone();
        drop(s);
        if wanted && engine::running_background_id().is_none() {
            self.apply(&last);
        }
    }

    // ───────────────────────────── settings page ─────────────────────────────

    fn fill_settings(&self) {
        let Some(w) = self.win() else { return };
        let mut screens = if self.offline { Vec::new() } else { engine::connected_screens() };
        if screens.is_empty() {
            screens.push("HDMI-A-1".into());
        }
        {
            let mut s = self.settings.borrow_mut();
            if !screens.contains(&s.screen) {
                s.screen = screens[0].clone();
                s.save();
            }
        }
        let s = self.settings.borrow();
        w.set_screens(ModelRc::new(VecModel::from(screens.iter().map(SharedString::from).collect::<Vec<_>>())));
        w.set_screen_index(screens.iter().position(|x| *x == s.screen).unwrap_or(0) as i32);
        w.set_scaling_index(SCALING.iter().position(|x| *x == s.scaling).unwrap_or(0) as i32);
        w.set_clamp_index(CLAMP.iter().position(|x| *x == s.clamp).unwrap_or(0) as i32);
        w.set_opt_autostart(autostart::is_enabled());
        w.set_opt_restore(s.restore_on_login);
        w.set_opt_tray(s.close_to_tray);
        w.set_opt_bases(s.show_preset_bases);
        w.set_opt_steam(s.auto_start_steam);
        w.set_fps(s.fps.clamp(5, 240));
        w.set_opt_particles(s.disable_particles);
        w.set_opt_mouse(s.disable_mouse);
        w.set_opt_parallax(s.disable_parallax);
        w.set_opt_audio(s.audio_processing);
        w.set_opt_mute(s.mute);
        w.set_volume(s.volume.clamp(0, 100) as f32);
    }

    fn setting_changed(self: &Rc<Self>, key: &str) {
        let Some(w) = self.win() else { return };
        if key == "autostart" {
            if !self.offline {
                autostart::set_enabled(w.get_opt_autostart());
            }
            return;
        }
        {
            let mut s = self.settings.borrow_mut();
            match key {
                "restore_on_login" => s.restore_on_login = w.get_opt_restore(),
                "close_to_tray" => s.close_to_tray = w.get_opt_tray(),
                "show_preset_bases" => s.show_preset_bases = w.get_opt_bases(),
                "auto_start_steam" => s.auto_start_steam = w.get_opt_steam(),
                "screen" => s.screen = w.get_screens().row_data(w.get_screen_index() as usize).unwrap_or_default().into(),
                "scaling" => s.scaling = SCALING.get(w.get_scaling_index() as usize).unwrap_or(&"default").to_string(),
                "clamp" => s.clamp = CLAMP.get(w.get_clamp_index() as usize).unwrap_or(&"clamp").to_string(),
                "fps" => s.fps = w.get_fps().clamp(5, 240),
                "disable_particles" => s.disable_particles = w.get_opt_particles(),
                "disable_mouse" => s.disable_mouse = w.get_opt_mouse(),
                "disable_parallax" => s.disable_parallax = w.get_opt_parallax(),
                "audio_processing" => s.audio_processing = w.get_opt_audio(),
                "mute" => s.mute = w.get_opt_mute(),
                "volume" => s.volume = w.get_volume().round() as i32,
                _ => return,
            }
            s.save();
        }
        match key {
            "show_preset_bases" => self.apply_filter(),
            "restore_on_login" | "close_to_tray" | "auto_start_steam" => {}
            _ => {
                // Restart the running wallpaper once option changes settle, so they take effect.
                let weak = Rc::downgrade(self);
                self.reapply_timer.start(TimerMode::SingleShot, Duration::from_millis(800), move || {
                    if let Some(app) = weak.upgrade() {
                        app.reapply();
                    }
                });
            }
        }
    }

    // ───────────────────────────── customize ─────────────────────────────

    pub fn open_customize(self: &Rc<Self>, id: &str) {
        let Some(w) = self.win() else { return };
        let by_id = self.by_id.borrow();
        let Some(wp) = by_id.get(id) else { return };
        let mut rows = Vec::new();
        let mut defaults = library::property_defaults(wp, &by_id);
        let mut overrides = self.settings.borrow().property_overrides.get(id).cloned().unwrap_or_default();
        if engine::can_resize() {
            let d = json!({"type": "slider", "min": 20, "max": 200, "step": 5});
            rows.push((SIZE_ROW.to_string(), d, "slider".to_string(), "Size on screen (%)".to_string()));
            defaults.insert(SIZE_ROW.into(), "100".into());
            if let Some(size) = self.settings.borrow().sizes.get(id) {
                overrides.insert(SIZE_ROW.into(), size.to_string());
            }
        }
        for (name, d) in library::editable_properties(wp, &by_id) {
            let kind = d.get("type").and_then(Value::as_str).unwrap_or("").to_string();
            let text = library::label_of(&d);
            if kind == "text" {
                if !text.is_empty() && text.chars().count() <= MAX_HEADER_LENGTH {
                    rows.push((name, d, "header".to_string(), text));
                }
                continue;
            }
            let title = if text.is_empty() { name.clone() } else { text };
            rows.push((name, d, kind, title));
        }
        let state = Customize {
            wp_id: wp.id.clone(),
            defaults,
            overrides,
            rows,
            shown: Vec::new(),
            picking: None,
        };
        w.set_customize_title(wp.title.as_str().into());
        drop(by_id);
        *self.customize.borrow_mut() = Some(state);
        self.refresh_property_rows(true);
        w.set_picker_open(false);
        w.set_customize_open(true);
    }

    fn close_customize(&self) {
        *self.customize.borrow_mut() = None;
        if let Some(w) = self.win() {
            w.set_picker_open(false);
            w.set_customize_open(false);
            w.set_prop_rows(ModelRc::default());
        }
    }

    fn value_of(c: &Customize, name: &str) -> Option<String> {
        c.overrides.get(name).or_else(|| c.defaults.get(name)).cloned()
    }

    fn row_for(c: &Customize, name: &str, d: &Value, kind: &str, title: &str) -> PropRow {
        let value = Self::value_of(c, name).unwrap_or_default();
        let mut row = PropRow {
            name: name.into(),
            kind: kind.into(),
            title: title.into(),
            value: value.as_str().into(),
            ..Default::default()
        };
        match kind {
            "slider" => {
                let s = SliderSpec::of(d);
                row.minimum = s.low as f32;
                row.maximum = s.high as f32;
                row.step = s.step as f32;
                let i = value.trim().parse::<f64>().map(|v| ((v - s.low) / s.step).round_ties_even()).unwrap_or(0.0);
                row.number = (s.low + i * s.step) as f32;
            }
            "combo" => {
                let opts = combo_options(d);
                row.options = ModelRc::new(VecModel::from(
                    opts.iter().map(|(label, _)| SharedString::from(label.as_str())).collect::<Vec<_>>(),
                ));
                row.option_index = opts.iter().position(|(_, v)| *v == value).unwrap_or(0) as i32;
            }
            "color" => row.color = parse_rgb(&value),
            _ => {}
        }
        row
    }

    /// Recompute which rows are visible (conditions) and update the model.
    fn refresh_property_rows(&self, rebuild: bool) {
        let Some(w) = self.win() else { return };
        let mut guard = self.customize.borrow_mut();
        let Some(c) = guard.as_mut() else { return };
        let values: BTreeMap<String, String> =
            c.defaults.keys().filter_map(|n| Self::value_of(c, n).map(|v| (n.clone(), v))).collect();
        let shown: Vec<String> = c
            .rows
            .iter()
            .filter(|(_, d, _, _)| library::condition_met(d.get("condition").and_then(Value::as_str).unwrap_or(""), &values))
            .map(|(n, ..)| n.clone())
            .collect();
        if rebuild || shown != c.shown {
            let rows: Vec<PropRow> = c
                .rows
                .iter()
                .filter(|(n, ..)| shown.contains(n))
                .map(|(n, d, k, t)| Self::row_for(c, n, d, k, t))
                .collect();
            c.shown = shown;
            w.set_prop_rows(ModelRc::new(VecModel::from(rows)));
        } else {
            // Same rows: update values in place so sliders and the scroll position stay put.
            let model = w.get_prop_rows();
            for i in 0..model.row_count() {
                let Some(old) = model.row_data(i) else { continue };
                if let Some((n, d, k, t)) = c.rows.iter().find(|(n, ..)| n.as_str() == old.name.as_str()) {
                    let new = Self::row_for(c, n, d, k, t);
                    if new.value != old.value {
                        model.set_row_data(i, new);
                    }
                }
            }
        }
        w.set_customize_changed(!c.overrides.is_empty());
    }

    fn slider_text(&self, name: &str, v: f32) -> String {
        let guard = self.customize.borrow();
        let Some(c) = guard.as_ref() else { return String::new() };
        let Some((_, d, ..)) = c.rows.iter().find(|(n, ..)| n == name) else { return String::new() };
        SliderSpec::of(d).text(v as f64)
    }

    fn property_set(self: &Rc<Self>, name: &str, value: &str) {
        let mut value = value.to_string();
        {
            let guard = self.customize.borrow();
            let Some(c) = guard.as_ref() else { return };
            let Some((_, d, kind, _)) = c.rows.iter().find(|(n, ..)| n == name) else { return };
            if kind == "combo" {
                // The view reports the chosen index; store the option's value.
                let opts = combo_options(d);
                let i: usize = value.parse().unwrap_or(0);
                value = opts.get(i).map(|(_, v)| v.clone()).unwrap_or_default();
            }
        }
        self.store_property(Some((name.to_string(), value)));
    }

    fn reset_properties(self: &Rc<Self>) {
        if let Some(c) = self.customize.borrow_mut().as_mut() {
            c.overrides.clear();
        }
        self.store_property(None);
        self.refresh_property_rows(true);
    }

    fn store_property(self: &Rc<Self>, change: Option<(String, String)>) {
        let wid = {
            let mut guard = self.customize.borrow_mut();
            let Some(c) = guard.as_mut() else { return };
            if let Some((name, value)) = change {
                if c.defaults.get(&name) == Some(&value) {
                    c.overrides.remove(&name);
                } else {
                    c.overrides.insert(name, value);
                }
            }
            let mut s = self.settings.borrow_mut();
            let mut properties = c.overrides.clone();
            match properties.remove(SIZE_ROW).and_then(|v| v.parse().ok()) {
                Some(size) => s.sizes.insert(c.wp_id.clone(), size),
                None => s.sizes.remove(&c.wp_id),
            };
            if properties.is_empty() {
                s.property_overrides.remove(&c.wp_id);
            } else {
                s.property_overrides.insert(c.wp_id.clone(), properties);
            }
            s.save();
            c.wp_id.clone()
        };
        self.refresh_property_rows(false);
        self.refresh_details();
        // A running wallpaper must restart to pick up changed settings; wait for edits to settle.
        if !self.offline && wid == self.settings.borrow().last_wallpaper && engine::running_background_id().is_some() {
            let weak = Rc::downgrade(self);
            self.restart_timer.start(TimerMode::SingleShot, Duration::from_millis(700), move || {
                if let Some(app) = weak.upgrade() {
                    let last = app.settings.borrow().last_wallpaper.clone();
                    app.apply(&last);
                }
            });
        }
    }

    // ───────────────────────────── colour picker ─────────────────────────────

    fn open_picker(&self, name: &str) {
        let Some(w) = self.win() else { return };
        let mut guard = self.customize.borrow_mut();
        let Some(c) = guard.as_mut() else { return };
        let Some((_, _, _, title)) = c.rows.iter().find(|(n, ..)| n == name) else { return };
        let color = parse_rgb(&Self::value_of(c, name).unwrap_or_default());
        let (h, s, v) = rgb_to_hsv(color.red(), color.green(), color.blue());
        w.set_picker_title(title.as_str().into());
        w.set_picker_original(color);
        w.set_picker_hue(h);
        w.set_picker_sat(s);
        w.set_picker_val(v);
        w.set_picker_hex(hex_of(color.red(), color.green(), color.blue()).into());
        c.picking = Some(name.to_string());
        w.set_picker_open(true);
    }

    fn picker_hsv_changed(&self) {
        let Some(w) = self.win() else { return };
        let (r, g, b) = hsv_to_rgb(w.get_picker_hue(), w.get_picker_sat(), w.get_picker_val());
        w.set_picker_hex(hex_of(r, g, b).into());
    }

    fn picker_hex(&self, text: &str) {
        let Some(w) = self.win() else { return };
        let t = text.trim().trim_start_matches('#');
        if t.len() != 6 {
            return;
        }
        let Ok(n) = u32::from_str_radix(t, 16) else { return };
        let (r, g, b) = ((n >> 16) as u8, (n >> 8) as u8, n as u8);
        let (h, s, v) = rgb_to_hsv(r, g, b);
        w.set_picker_hue(h);
        w.set_picker_sat(s);
        w.set_picker_val(v);
    }

    fn picker_accept(self: &Rc<Self>, _color: slint::Color) {
        let Some(w) = self.win() else { return };
        w.set_picker_open(false);
        let name = self.customize.borrow_mut().as_mut().and_then(|c| c.picking.take());
        let Some(name) = name else { return };
        let (r, g, b) = hsv_to_rgb(w.get_picker_hue(), w.get_picker_sat(), w.get_picker_val());
        let value = format!("{:.4} {:.4} {:.4}", r as f64 / 255.0, g as f64 / 255.0, b as f64 / 255.0);
        self.store_property(Some((name, value)));
    }
}

fn win_steam_check(app: &App) {
    if let Some(w) = app.win() {
        w.set_steam_missing(!steam::is_running());
    }
}

struct SliderSpec {
    low: f64,
    high: f64,
    step: f64,
    fraction: bool,
    precision: i32,
}

impl SliderSpec {
    fn of(d: &Value) -> SliderSpec {
        let num = |k: &str, default: f64| d.get(k).and_then(Value::as_f64).unwrap_or(default);
        let low = num("min", 0.0);
        let high = num("max", 1.0);
        let fraction = d.get("fraction").is_some_and(|f| f.as_bool().unwrap_or(f.as_f64().is_some_and(|n| n != 0.0)));
        let default_step = if fraction { (high - low) / 100.0 } else { 1.0 };
        let mut step = d.get("step").and_then(Value::as_f64).filter(|s| *s != 0.0).unwrap_or(default_step);
        if step == 0.0 || !step.is_finite() {
            step = 1.0;
        }
        SliderSpec { low, high, step, fraction, precision: num("precision", 3.0) as i32 }
    }

    /// The value at slider position v, snapped to the step and formatted like the Python version.
    fn text(&self, v: f64) -> String {
        let i = ((v - self.low) / self.step).round_ties_even().clamp(0.0, ((self.high - self.low) / self.step).round().max(1.0));
        let value = self.low + i * self.step;
        if self.fraction {
            let p = 10f64.powi(self.precision.clamp(0, 12));
            library::py_float((value * p).round_ties_even() / p)
        } else {
            format!("{}", value.round_ties_even() as i64)
        }
    }
}

/// (label, value) of a combo property's options.
fn combo_options(d: &Value) -> Vec<(String, String)> {
    d.get("options")
        .and_then(Value::as_array)
        .map(|opts| {
            opts.iter()
                .map(|o| {
                    let value = library::py_str(o.get("value").unwrap_or(&Value::Null));
                    let label = library::label(&library::py_str(o.get("label").unwrap_or(&Value::String(String::new()))));
                    (if label.is_empty() { value.clone() } else { label }, value)
                })
                .collect()
        })
        .unwrap_or_default()
}

fn parse_rgb(value: &str) -> slint::Color {
    let parts: Vec<f32> = value.split_whitespace().take(3).filter_map(|x| x.parse::<f32>().ok()).collect();
    if parts.len() == 3 && value.split_whitespace().take(3).count() == 3 {
        let c = |x: f32| (x.clamp(0.0, 1.0) * 255.0).round() as u8;
        slint::Color::from_rgb_u8(c(parts[0]), c(parts[1]), c(parts[2]))
    } else {
        slint::Color::from_rgb_u8(0, 0, 0)
    }
}

fn hex_of(r: u8, g: u8, b: u8) -> String {
    format!("#{r:02x}{g:02x}{b:02x}")
}

fn rgb_to_hsv(r: u8, g: u8, b: u8) -> (f32, f32, f32) {
    let (r, g, b) = (r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0);
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let d = max - min;
    let h = if d == 0.0 {
        0.0
    } else if max == r {
        60.0 * (((g - b) / d).rem_euclid(6.0))
    } else if max == g {
        60.0 * ((b - r) / d + 2.0)
    } else {
        60.0 * ((r - g) / d + 4.0)
    };
    (h, if max == 0.0 { 0.0 } else { d / max }, max)
}

fn hsv_to_rgb(h: f32, s: f32, v: f32) -> (u8, u8, u8) {
    let h = h.rem_euclid(360.0) / 60.0;
    let c = v * s;
    let x = c * (1.0 - (h % 2.0 - 1.0).abs());
    let (r, g, b) = match h as i32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let m = v - c;
    let to = |x: f32| ((x + m).clamp(0.0, 1.0) * 255.0).round() as u8;
    (to(r), to(g), to(b))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hsv_roundtrip() {
        for (r, g, b) in [(237u8, 13u8, 177u8), (0, 0, 0), (255, 255, 255), (12, 200, 90), (255, 0, 0)] {
            let (h, s, v) = rgb_to_hsv(r, g, b);
            assert_eq!(hsv_to_rgb(h, s, v), (r, g, b));
        }
    }

    #[test]
    fn slider_text_like_python() {
        let frac: Value = serde_json::json!({"min": 0, "max": 1, "fraction": true, "precision": 2});
        let s = SliderSpec::of(&frac);
        assert_eq!(s.text(0.3), "0.3");
        assert_eq!(s.text(1.0), "1.0");
        assert_eq!(s.text(0.0), "0.0");
        let int: Value = serde_json::json!({"min": 0, "max": 100});
        assert_eq!(SliderSpec::of(&int).text(42.4), "42");
    }

    #[test]
    fn rgb_parse() {
        assert_eq!(parse_rgb("1 0 0.5"), slint::Color::from_rgb_u8(255, 0, 128));
        assert_eq!(parse_rgb("bad"), slint::Color::from_rgb_u8(0, 0, 0));
    }
}
