//! The application controller: owns the state, the (optional) main window and the tray icon.
//! The window is created when it is opened and dropped when it is closed to the tray, so the app
//! costs almost nothing while it only watches the wallpaper in the background.
//!
//! This file has the window, the tray, the status and starting wallpapers; each part of the window
//! has its own module with another `impl App`.

mod color;
mod customize;
mod library_page;
mod selection;
mod settings_page;

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use slint::{ComponentHandle, Image, ModelRc, Timer, TimerMode, VecModel};

use self::customize::Customize;
use self::selection::Preview;
use crate::details::WorkshopDetails;
use crate::library::{self, ById, Wallpaper};
use crate::media::Worker;
use crate::settings::Settings;
use crate::{MainWindow, Tile, Tray, engine, properties, steam};

const REFRESH: Duration = Duration::from_secs(3);

thread_local! {
    static APP: RefCell<Option<Rc<App>>> = const { RefCell::new(None) };
}

/// Connect a callback of the window or the tray to the application: `on!(self, win.on_stop, |app| …)`.
macro_rules! on {
    ($this:expr, $target:ident.$method:ident, |$app:ident $(, $arg:ident)*| $body:expr) => {{
        let weak = Rc::downgrade($this);
        $target.$method(move |$($arg),*| {
            if let Some($app) = weak.upgrade() {
                $body
            }
        });
    }};
}

/// Run `f` with the application on the UI thread (from any thread).
pub fn with_app(f: impl FnOnce(&Rc<App>) + Send + 'static) {
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(app) = APP.with(|a| a.borrow().clone()) {
            f(&app);
        }
    });
}

pub struct App {
    pub settings: RefCell<Settings>,
    /// Screenshot/test mode: no engine, no tray, synchronous thumbnails, nothing saved.
    pub offline: bool,

    // the library
    items: RefCell<Vec<Wallpaper>>,
    by_id: RefCell<ById>,
    /// what the library looked like on disk when it was last read
    signature: RefCell<Option<library::Signature>>,
    /// (id, title) of subscribed items that are not downloaded yet
    pending: RefCell<Vec<(String, String)>>,
    details: WorkshopDetails,

    // the window and the tray
    window: RefCell<Option<MainWindow>>,
    tray: RefCell<Option<Tray>>,
    tiles: Rc<VecModel<Tile>>,
    /// the preview file of every tile, in the same order
    tile_previews: RefCell<Vec<Option<PathBuf>>>,
    thumbs: RefCell<HashMap<PathBuf, Image>>,
    thumbs_queued: RefCell<HashSet<PathBuf>>,
    /// what the filter lists offer, without the first entry ("All …")
    type_values: RefCell<Vec<String>>,
    tag_values: RefCell<Vec<String>>,
    selected: RefCell<String>,
    preview: RefCell<Option<Preview>>,
    preview_generation: Cell<u64>,
    customize: RefCell<Option<Customize>>,

    // the running wallpaper
    running_id: RefCell<Option<String>>,
    /// we started one, so if it's gone, it crashed
    expect_running: Cell<bool>,

    worker: Worker,
    tick_timer: Timer,
    toast_timer: Timer,
    reapply_timer: Timer,
    restart_timer: Timer,
}

impl App {
    pub fn new(settings: Settings, offline: bool) -> Rc<App> {
        let app = Rc::new(App {
            settings: RefCell::new(settings),
            offline,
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
            preview: RefCell::default(),
            preview_generation: Cell::new(0),
            customize: RefCell::default(),
            running_id: RefCell::default(),
            expect_running: Cell::new(false),
            worker: Worker::new("thumbnails"),
            tick_timer: Timer::default(),
            toast_timer: Timer::default(),
            reapply_timer: Timer::default(),
            restart_timer: Timer::default(),
        });
        APP.with(|a| *a.borrow_mut() = Some(app.clone()));
        app
    }

    // ───────────────────────────── lifecycle ─────────────────────────────

    /// Run `f` once after `delay`; asking again before that starts the wait over.
    fn after(self: &Rc<Self>, timer: &Timer, delay: Duration, f: impl Fn(&Rc<App>) + 'static) {
        let weak = Rc::downgrade(self);
        timer.start(TimerMode::SingleShot, delay, move || {
            if let Some(app) = weak.upgrade() {
                f(&app);
            }
        });
    }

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
        on!(self, tray.on_open, |app| app.show_window());
        on!(self, tray.on_toggle, |app| if app.window_visible() { app.close_window() } else { app.show_window() });
        on!(self, tray.on_start_last, |app| app.apply_last());
        on!(self, tray.on_stop, |app| app.stop());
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
                    self.check_steam();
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
        drop(win); // only now: closing it must not find `window` borrowed
    }

    pub fn win(&self) -> Option<MainWindow> {
        self.window.borrow().as_ref().map(|w| w.clone_strong())
    }

    // ───────────────────────────── wiring ─────────────────────────────

    fn wire(self: &Rc<Self>, win: &MainWindow) {
        win.set_tiles(ModelRc::from(self.tiles.clone()));
        let weak = Rc::downgrade(self);
        win.window().on_close_requested(move || {
            if let Some(app) = weak.upgrade() {
                app.close_window();
            }
            slint::CloseRequestResponse::KeepWindowShown
        });
        on!(self, win.on_select, |app, id| app.select(&id));
        on!(self, win.on_apply, |app, id| app.apply(&id));
        on!(self, win.on_customize, |app, id| app.open_customize(&id));
        on!(self, win.on_toggle_favorite, |app, id| app.toggle_favorite(&id));
        on!(self, win.on_open_workshop, |_app, id| steam::open(&steam::item_url(&id)));
        on!(self, win.on_open_folder, |app, id| {
            if let Some(wp) = app.by_id.borrow().get(id.as_str()) {
                steam::open_with_desktop(&wp.folder.to_string_lossy());
            }
        });
        on!(self, win.on_copy_id, |app, id| app.copy_text(&id));
        on!(self, win.on_remove, |app, id| app.remove(&id));
        on!(self, win.on_get_base, |app| {
            let dep = app.by_id.borrow().get(app.selected.borrow().as_str()).and_then(|w| w.dependency.clone());
            if let Some(dep) = dep {
                steam::open(&steam::item_url(&dep));
            }
        });
        on!(self, win.on_stop, |app| app.stop());
        on!(self, win.on_browse_workshop, |app| {
            if app.settings.borrow().auto_start_steam || steam::is_running() {
                steam::open(steam::WORKSHOP_HOME);
            } else {
                app.toast("Steam isn't running. Start it to browse the Workshop (or turn on auto-start in Settings).", 8);
            }
        });
        on!(self, win.on_start_steam, |app| {
            steam::start();
            app.toast("Starting Steam…", 4);
        });
        on!(self, win.on_filters_changed, |app| app.apply_filter());
        on!(self, win.on_setting_changed, |app, key| app.setting_changed(&key));
        on!(self, win.on_close_customize, |app| app.close_customize());
        on!(self, win.on_reset_properties, |app| app.reset_properties());
        on!(self, win.on_property_set, |app, name, value| app.property_set(&name, &value));
        on!(self, win.on_pick_color, |app, name| app.open_picker(&name));
        on!(self, win.on_picker_hex_entered, |app, text| app.picker_hex(&text));
        on!(self, win.on_picker_hsv_changed, |app| app.picker_hsv_changed());
        on!(self, win.on_picker_accept, |app, _color| app.picker_accept());
        on!(self, win.on_picker_cancel, |app| {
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
        if !wl_copy(text)
            && let Some(w) = self.win()
        {
            w.invoke_copy_to_clipboard(text.into());
        }
        self.toast(&format!("Copied {text}"), 3);
    }

    fn check_steam(&self) {
        if !self.offline
            && let Some(w) = self.win()
        {
            w.set_steam_missing(!steam::is_running());
        }
    }

    /// Periodic refresh: library changes, Steam, and which wallpaper runs.
    pub fn tick(self: &Rc<Self>) {
        if self.window.borrow().is_some() {
            self.rescan();
            self.check_steam();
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
            && library::base(last, &by_id).is_some_and(|base| base.id == background_id)
        {
            return Some(last.clone());
        }
        by_id.get(background_id).cloned()
    }

    // ───────────────────────────── engine ─────────────────────────────

    pub fn apply(self: &Rc<Self>, id: &str) {
        if self.items.borrow().is_empty() {
            self.load_items();
        }
        let found = {
            let by_id = self.by_id.borrow();
            let settings = self.settings.borrow();
            by_id.get(id).and_then(|wp| {
                let web = library::base(wp, &by_id)?.kind == "web";
                let (background, props) =
                    properties::launch_spec(wp, &by_id, settings.property_overrides.get(id))?;
                Some((background, props, web, wp.title.clone()))
            })
        };
        let Some((background, props, web, title)) = found else {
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

    /// Start the wallpaper that was used last.
    fn apply_last(self: &Rc<Self>) {
        let last = self.settings.borrow().last_wallpaper.clone();
        self.apply(&last);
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
}

/// Copy with wl-copy, which works without a focused window. False if it can't be used.
fn wl_copy(text: &str) -> bool {
    use std::io::Write;
    use std::process::{Command, Stdio};
    if std::env::var_os("WAYLAND_DISPLAY").is_none() {
        return false;
    }
    let child = Command::new("wl-copy").stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null()).spawn();
    let Ok(mut child) = child else { return false };
    let written = child.stdin.take().is_some_and(|mut input| input.write_all(text.as_bytes()).is_ok());
    let _ = child.wait();
    written
}
