//! Titles and preview images of Workshop items that are not downloaded yet, from Steam's public API.
//! Same cache files as the Python version: ~/.cache/wpe-gui/workshop_details.json and previews/.

use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use serde_json::Value;

use crate::settings::cache_dir;

const DETAILS_API: &str = "https://api.steampowered.com/ISteamRemoteStorage/GetPublishedFileDetails/v1/";

fn details_file() -> PathBuf {
    cache_dir().join("workshop_details.json")
}

fn preview_dir() -> PathBuf {
    cache_dir().join("previews")
}

#[derive(Default)]
struct Inner {
    details: BTreeMap<String, BTreeMap<String, String>>,
    requested: HashSet<String>,
}

#[derive(Clone, Default)]
pub struct WorkshopDetails {
    inner: Arc<Mutex<Inner>>,
}

impl WorkshopDetails {
    pub fn load() -> WorkshopDetails {
        let details = std::fs::read_to_string(details_file())
            .ok()
            .and_then(|t| serde_json::from_str::<BTreeMap<String, BTreeMap<String, Value>>>(&t).ok())
            .map(|m| {
                m.into_iter()
                    .map(|(k, v)| (k, v.into_iter().filter_map(|(a, b)| b.as_str().map(|s| (a, s.to_string()))).collect()))
                    .collect()
            })
            .unwrap_or_default();
        WorkshopDetails { inner: Arc::new(Mutex::new(Inner { details, requested: HashSet::new() })) }
    }

    pub fn title(&self, id: &str) -> Option<String> {
        self.inner.lock().unwrap().details.get(id).and_then(|d| d.get("title").cloned())
    }

    pub fn preview(&self, id: &str) -> Option<PathBuf> {
        let name = self.inner.lock().unwrap().details.get(id).and_then(|d| d.get("preview_file").cloned())?;
        let path = preview_dir().join(name);
        path.is_file().then_some(path)
    }

    fn save(inner: &Inner) {
        let _ = std::fs::create_dir_all(cache_dir());
        if let Ok(text) = serde_json::to_string_pretty(&inner.details) {
            let _ = std::fs::write(details_file(), text);
        }
    }

    /// Fetch details for ids we know nothing about, on a background thread; `updated` runs (on that
    /// thread) whenever new titles or previews have been stored.
    pub fn request(&self, ids: &[String], updated: impl Fn() + Send + Sync + 'static) {
        let wanted: Vec<String> = {
            let mut inner = self.inner.lock().unwrap();
            let wanted: Vec<String> = ids
                .iter()
                .filter(|i| !inner.details.contains_key(*i) && !inner.requested.contains(*i))
                .cloned()
                .collect();
            inner.requested.extend(wanted.iter().cloned());
            wanted
        };
        if wanted.is_empty() {
            return;
        }
        let this = self.clone();
        let _ = std::thread::Builder::new().name("workshop-details".into()).spawn(move || this.fetch(wanted, updated));
    }

    fn fetch(&self, wanted: Vec<String>, updated: impl Fn()) {
        let mut form: Vec<(String, String)> = vec![("itemcount".into(), wanted.len().to_string())];
        form.extend(wanted.iter().enumerate().map(|(n, id)| (format!("publishedfileids[{n}]"), id.clone())));
        let Ok(mut response) = ureq::post(DETAILS_API).send_form(form) else { return };
        let Ok(text) = response.body_mut().read_to_string() else { return };
        let Ok(json) = serde_json::from_str::<Value>(&text) else { return };
        let Some(files) = json.pointer("/response/publishedfiledetails").and_then(Value::as_array) else { return };
        let mut previews = Vec::new();
        {
            let mut inner = self.inner.lock().unwrap();
            for f in files {
                if f.get("result").and_then(Value::as_i64) != Some(1) {
                    continue;
                }
                let id = match f.get("publishedfileid") {
                    Some(Value::String(s)) => s.clone(),
                    Some(v) => v.to_string(),
                    None => continue,
                };
                let title = f.get("title").and_then(Value::as_str).filter(|t| !t.is_empty()).unwrap_or(&id).to_string();
                inner.details.insert(id.clone(), BTreeMap::from([("title".to_string(), title)]));
                if let Some(url) = f.get("preview_url").and_then(Value::as_str).filter(|u| !u.is_empty()) {
                    previews.push((id, url.to_string()));
                }
            }
            Self::save(&inner);
        }
        updated();
        for (id, url) in previews {
            let Ok(mut response) = ureq::get(&url).call() else { continue };
            let Ok(data) = response.body_mut().with_config().limit(64 << 20).read_to_vec() else { continue };
            let name = format!("{id}.{}", if data.starts_with(b"GIF") { "gif" } else { "jpg" });
            let _ = std::fs::create_dir_all(preview_dir());
            if std::fs::write(preview_dir().join(&name), &data).is_ok() {
                let mut inner = self.inner.lock().unwrap();
                inner.details.entry(id).or_default().insert("preview_file".into(), name);
                Self::save(&inner);
            }
            updated();
        }
    }
}
