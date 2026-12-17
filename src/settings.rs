//! User settings, stored in the same JSON file and format as the Python version of wpe-gui.

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

pub const APP_NAME: &str = "wpe-gui";

pub fn home() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/"))
}

pub fn config_path() -> PathBuf {
    home().join(".config").join(APP_NAME).join("config.json")
}

pub fn state_dir() -> PathBuf {
    home().join(".local/state").join(APP_NAME)
}

pub fn cache_dir() -> PathBuf {
    home().join(".cache").join(APP_NAME)
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub screen: String,
    pub scaling: String,
    pub clamp: String,
    pub fps: i32,
    pub mute: bool,
    pub volume: i32,
    pub audio_processing: bool,
    pub disable_particles: bool,
    pub disable_mouse: bool,
    pub disable_parallax: bool,
    pub restore_on_login: bool,
    pub close_to_tray: bool,
    pub last_wallpaper: String,
    pub show_preset_bases: bool,
    pub auto_start_steam: bool,
    pub favorites: Vec<String>,
    /// wallpaper id -> size in percent, only where it isn't 100
    pub sizes: BTreeMap<String, u32>,
    /// wallpaper id -> {property: value}
    pub property_overrides: BTreeMap<String, BTreeMap<String, String>>,
    /// False in the screenshot/test mode: nothing is written to disk.
    #[serde(skip)]
    pub persist: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            screen: String::new(),
            scaling: "default".into(),
            clamp: "clamp".into(),
            fps: 30,
            mute: true,
            volume: 15,
            audio_processing: true,
            disable_particles: false,
            disable_mouse: false,
            disable_parallax: false,
            restore_on_login: true,
            close_to_tray: true,
            last_wallpaper: String::new(),
            show_preset_bases: false,
            auto_start_steam: true,
            favorites: Vec::new(),
            sizes: BTreeMap::new(),
            property_overrides: BTreeMap::new(),
            persist: true,
        }
    }
}

impl Settings {
    pub fn load() -> Settings {
        let mut s = std::fs::read_to_string(config_path())
            .ok()
            .and_then(|text| Self::from_json(&text))
            .unwrap_or_default();
        s.persist = true;
        s
    }

    /// Parse leniently like the Python version: unknown keys are ignored, and a key with a wrong type
    /// falls back to its default instead of discarding the whole file.
    pub fn from_json(text: &str) -> Option<Settings> {
        let value: serde_json::Value = serde_json::from_str(text).ok()?;
        let obj = value.as_object()?;
        let mut merged = serde_json::to_value(Settings::default()).ok()?;
        let defaults = merged.as_object_mut()?;
        for (key, v) in obj {
            if let Some(slot) = defaults.get_mut(key) {
                let previous = std::mem::replace(slot, v.clone());
                // Validate this one key by round-tripping; restore the default if it doesn't fit.
                if serde_json::from_value::<Settings>(serde_json::Value::Object(defaults.clone())).is_err() {
                    *defaults.get_mut(key).unwrap() = previous;
                }
            }
        }
        serde_json::from_value(merged).ok()
    }

    pub fn save(&self) {
        if !self.persist {
            return;
        }
        let path = config_path();
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(text) = serde_json::to_string_pretty(self) {
            // Write a temp file and rename, so a crash never leaves a half-written config.
            let tmp = path.with_extension("json.tmp");
            if std::fs::write(&tmp, text).is_ok() {
                let _ = std::fs::rename(&tmp, &path);
            }
        }
    }

    pub fn is_favorite(&self, id: &str) -> bool {
        self.favorites.iter().any(|f| f == id)
    }

    pub fn toggle_favorite(&mut self, id: &str) {
        if let Some(i) = self.favorites.iter().position(|f| f == id) {
            self.favorites.remove(i);
        } else {
            self.favorites.push(id.to_string());
        }
        self.save();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lenient_parse() {
        let s = Settings::from_json(r#"{"fps": 60, "mute": "yes", "unknown": 1, "favorites": ["1"]}"#).unwrap();
        assert_eq!(s.fps, 60);
        assert!(s.mute); // wrong type -> default
        assert_eq!(s.favorites, vec!["1".to_string()]);
        assert_eq!(s.scaling, "default");
    }

    #[test]
    fn roundtrip_keeps_python_keys() {
        let text = serde_json::to_string_pretty(&Settings::default()).unwrap();
        assert!(!text.contains("persist"));
        for key in ["screen", "property_overrides", "auto_start_steam", "show_preset_bases"] {
            assert!(text.contains(key));
        }
    }
}
