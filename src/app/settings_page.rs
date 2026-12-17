//! The Settings page: showing the saved settings and storing what the user changes.

use std::rc::Rc;
use std::time::Duration;

use slint::{Model, ModelRc, SharedString, VecModel};

use super::App;
use crate::{autostart, engine};

const SCALING: [&str; 4] = ["default", "fill", "fit", "stretch"];
const CLAMP: [&str; 3] = ["clamp", "border", "repeat"];

/// Index of the value in a list of options, the first one if it isn't there.
fn index_of<T: AsRef<str>>(options: &[T], value: &str) -> i32 {
    options.iter().position(|o| o.as_ref() == value).unwrap_or(0) as i32
}

fn option_at(options: &[&str], index: i32) -> String {
    options.get(index as usize).unwrap_or(&options[0]).to_string()
}

impl App {
    pub(super) fn fill_settings(&self) {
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
        w.set_screens(ModelRc::new(VecModel::from_iter(screens.iter().map(SharedString::from))));
        w.set_screen_index(index_of(&screens, &s.screen));
        w.set_scaling_index(index_of(&SCALING, &s.scaling));
        w.set_clamp_index(index_of(&CLAMP, &s.clamp));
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

    pub(super) fn setting_changed(self: &Rc<Self>, key: &str) {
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
                "screen" => {
                    s.screen = w.get_screens().row_data(w.get_screen_index() as usize).unwrap_or_default().into();
                }
                "scaling" => s.scaling = option_at(&SCALING, w.get_scaling_index()),
                "clamp" => s.clamp = option_at(&CLAMP, w.get_clamp_index()),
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
            // Restart the running wallpaper once option changes settle, so they take effect.
            _ => self.after(&self.reapply_timer, Duration::from_millis(800), |app| app.reapply()),
        }
    }
}
