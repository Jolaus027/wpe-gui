//! Wallpaper Engine Workshop items on disk: finding them, reading what they are, and which can run.

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use regex::Regex;
use serde_json::{Map, Value};

use crate::settings::home;

const WORKSHOP_SUBDIR: &str = "steamapps/workshop/content/431960";
const WORKSHOP_ACF: &str = "steamapps/workshop/appworkshop_431960.acf";

pub fn type_info(kind: &str) -> String {
    match kind {
        "scene" => "Scene: rendered natively with OpenGL. The best supported type.".into(),
        "video" => "Video: decoded by mpv with hardware decoding. Usually light.".into(),
        "web" => "Web: an HTML page rendered by an embedded Chromium (CEF). The heaviest type: extra \
                  processes and more RAM. Rendered at 60 FPS or more."
            .into(),
        "application" => "Application: a Windows program. Not supported on Linux.".into(),
        "preset" => "Preset: saved settings for another wallpaper (its base).".into(),
        other => format!("Type: {other}"),
    }
}

#[derive(Debug, Clone)]
pub struct Wallpaper {
    pub id: String,
    pub title: String,
    pub kind: String,
    pub folder: PathBuf,
    pub preview: Option<PathBuf>,
    pub dependency: Option<String>,
    pub preset: Map<String, Value>,
    /// name -> definition from project.json, in the author's order
    pub properties: Map<String, Value>,
    /// Workshop tags, plus `MUSIC_TAG` where it fits (see `tag_music`)
    pub tags: Vec<String>,
    /// reacts to the sound playing on the computer
    pub audio: bool,
    /// shows the song that is playing (title, cover…)
    pub media: bool,
}

pub const MUSIC_TAG: &str = "Music";

pub fn steam_roots() -> Vec<PathBuf> {
    let h = home();
    vec![h.join(".local/share/Steam"), h.join(".steam/steam")]
}

pub fn workshop_dirs() -> Vec<PathBuf> {
    let mut seen = BTreeSet::new();
    let mut dirs = Vec::new();
    for root in steam_roots() {
        let d = root.join(WORKSHOP_SUBDIR);
        if d.is_dir() {
            let real = d.canonicalize().unwrap_or_else(|_| d.clone());
            if seen.insert(real) {
                dirs.push(d);
            }
        }
    }
    dirs
}

/// Workshop item ids the Steam account is subscribed to, downloaded or not.
pub fn subscribed_ids() -> BTreeSet<String> {
    static SECTION: OnceLock<Regex> = OnceLock::new();
    static ITEM: OnceLock<Regex> = OnceLock::new();
    let section = SECTION.get_or_init(|| Regex::new(r#"(?s)"WorkshopItemDetails"\s*\{(.*?)\n\t\}"#).unwrap());
    let item = ITEM.get_or_init(|| Regex::new(r#"(?m)^\t\t"(\d+)""#).unwrap());
    let mut ids = BTreeSet::new();
    for root in steam_roots() {
        let Ok(bytes) = std::fs::read(root.join(WORKSHOP_ACF)) else { continue };
        let text = String::from_utf8_lossy(&bytes);
        if let Some(m) = section.captures(&text) {
            for c in item.captures_iter(&m[1]) {
                ids.insert(c[1].to_string());
            }
        }
    }
    ids
}

fn mtime_ns(path: &Path) -> Option<i128> {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(path).ok().map(|m| m.mtime() as i128 * 1_000_000_000 + m.mtime_nsec() as i128)
}

/// (name, modification time in ns) of every item and of Steam's list of items.
pub type Signature = Vec<(String, Option<i128>)>;

/// Cheap fingerprint used by the periodic rescan; changes when items are added, removed or updated.
pub fn signature() -> Signature {
    let mut sig = Vec::new();
    for root in steam_roots() {
        if let Some(t) = mtime_ns(&root.join(WORKSHOP_ACF)) {
            sig.push((root.to_string_lossy().into_owned(), Some(t)));
        }
    }
    for wdir in workshop_dirs() {
        if let Ok(entries) = std::fs::read_dir(&wdir) {
            for e in entries.flatten() {
                sig.push((e.file_name().to_string_lossy().into_owned(), mtime_ns(&e.path().join("project.json"))));
            }
        }
    }
    sig.sort();
    sig
}

/// A non-empty text; ids are numbers in some files.
fn text_of(v: Option<&Value>) -> Option<String> {
    match v? {
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

/// Whether the scripts of a scene ask for the playing song.
fn shows_song(folder: &Path, scene: &str) -> bool {
    static EVENTS: OnceLock<regex::bytes::Regex> = OnceLock::new();
    let events = EVENTS
        .get_or_init(|| regex::bytes::Regex::new("mediaPropertiesChanged|mediaThumbnailChanged").unwrap());
    packed_file(&folder.join(scene).with_extension("pkg"), scene).is_some_and(|data| events.is_match(&data))
}

pub fn parse_item(folder: &Path, data: &Value) -> Wallpaper {
    let id = folder.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let preview = text_of(data.get("preview")).map(|p| folder.join(p)).filter(|p| p.is_file());
    let dependency = text_of(data.get("dependency"));
    let kind = text_of(data.get("type"))
        .unwrap_or_else(|| if dependency.is_some() { "preset".into() } else { "unknown".into() })
        .to_lowercase();
    let obj = |v: Option<&Value>| v.and_then(Value::as_object).cloned().unwrap_or_default();
    let audio = data.pointer("/general/supportsaudioprocessing").and_then(Value::as_bool).unwrap_or(false);
    let media = kind == "scene" && text_of(data.get("file")).is_some_and(|scene| shows_song(folder, &scene));
    Wallpaper {
        title: text_of(data.get("title")).unwrap_or_else(|| id.clone()),
        id,
        kind,
        folder: folder.to_path_buf(),
        preview,
        dependency,
        preset: obj(data.get("preset")),
        properties: obj(data.get("general").and_then(|g| g.get("properties"))),
        tags: data
            .get("tags")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(|t| t.as_str().map(String::from)).collect())
            .unwrap_or_default(),
        audio,
        media,
    }
}

/// Reads one file out of a Wallpaper Engine package: version, file count, (name, offset, length) of every
/// file, then the data. Strings are length-prefixed, numbers little-endian u32.
fn packed_file(pkg: &Path, name: &str) -> Option<Vec<u8>> {
    use std::io::{BufReader, Read, Seek, SeekFrom};
    fn num(f: &mut impl Read) -> Option<u32> {
        let mut b = [0; 4];
        f.read_exact(&mut b).ok()?;
        Some(u32::from_le_bytes(b))
    }
    fn text(f: &mut impl Read) -> Option<Vec<u8>> {
        let len = num(f).filter(|n| *n <= 4096)?;
        let mut b = vec![0; len as usize];
        f.read_exact(&mut b).ok()?;
        Some(b)
    }
    let mut f = BufReader::new(std::fs::File::open(pkg).ok()?);
    text(&mut f)?;
    let mut found = None;
    for _ in 0..num(&mut f)? {
        let (entry, offset, len) = (text(&mut f)?, num(&mut f)?, num(&mut f)?);
        if entry == name.as_bytes() {
            found = Some((offset, len));
        }
    }
    let (offset, len) = found?;
    f.seek(SeekFrom::Current(offset as i64)).ok()?;
    let mut data = Vec::new();
    f.take(len as u64).read_to_end(&mut data).ok()?;
    Some(data)
}

/// Adds `MUSIC_TAG` to wallpapers that react to music or show the playing song, and to their presets.
/// Only scenes: the engine can't send sound to web wallpapers.
fn tag_music(items: &mut [Wallpaper]) {
    let music: BTreeSet<String> =
        items.iter().filter(|w| w.kind == "scene" && (w.audio || w.media)).map(|w| w.id.clone()).collect();
    for w in items {
        if music.contains(w.dependency.as_ref().unwrap_or(&w.id)) && !w.tags.iter().any(|t| t == MUSIC_TAG) {
            w.tags.push(MUSIC_TAG.into());
        }
    }
}

/// One line for the details panel, or None if the wallpaper has nothing to do with music.
pub fn music_info(wp: &Wallpaper) -> Option<&'static str> {
    match (wp.kind.as_str(), wp.audio, wp.media) {
        ("scene", true, true) => Some("Music: reacts to sound and shows the playing song."),
        ("scene", true, false) => Some("Music: reacts to sound."),
        ("scene", false, true) => Some("Music: shows the playing song."),
        ("web", true, _) => Some("Its sound effects don't work on Linux: the engine can't send sound to web wallpapers."),
        _ => None,
    }
}

/// Every downloaded Workshop item.
pub fn scan() -> Vec<Wallpaper> {
    let mut items = Vec::new();
    for wdir in workshop_dirs() {
        let Ok(entries) = std::fs::read_dir(&wdir) else { continue };
        let mut folders: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
        folders.sort();
        for folder in folders {
            let Ok(bytes) = std::fs::read(folder.join("project.json")) else { continue };
            let Ok(data) = serde_json::from_str::<Value>(&String::from_utf8_lossy(&bytes)) else { continue };
            if data.is_object() {
                items.push(parse_item(&folder, &data));
            }
        }
    }
    tag_music(&mut items);
    items
}

pub type ById = HashMap<String, Wallpaper>;

pub fn by_id(items: &[Wallpaper]) -> ById {
    items.iter().map(|w| (w.id.clone(), w.clone())).collect()
}

/// The wallpaper that really runs: the one a preset is for, or the wallpaper itself. None if it's missing.
pub fn base<'a>(wp: &'a Wallpaper, by_id: &'a ById) -> Option<&'a Wallpaper> {
    match &wp.dependency {
        Some(dep) => by_id.get(dep),
        None => Some(wp),
    }
}

/// Whether the engine can run it: not Windows programs, and not presets without their base.
pub fn can_run(wp: &Wallpaper, by_id: &ById) -> bool {
    wp.kind != "application" && base(wp, by_id).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn music_tag() {
        let dir = std::env::temp_dir().join(format!("wpe-gui-test-music-{}", std::process::id()));
        let item = |id: &str, json: &str, scene: &str| {
            let folder = dir.join(id);
            std::fs::create_dir_all(&folder).unwrap();
            let mut pkg = Vec::new();
            let num = |pkg: &mut Vec<u8>, n: usize| pkg.extend((n as u32).to_le_bytes());
            let text = |pkg: &mut Vec<u8>, t: &str| {
                num(pkg, t.len());
                pkg.extend(t.as_bytes());
            };
            text(&mut pkg, "PKGV0018");
            num(&mut pkg, 2);
            for (name, offset, len) in [("other.json", 0, 3), ("scene.json", 3, scene.len())] {
                text(&mut pkg, name);
                num(&mut pkg, offset);
                num(&mut pkg, len);
            }
            pkg.extend(b"abc");
            pkg.extend(scene.as_bytes());
            std::fs::write(folder.join("scene.pkg"), pkg).unwrap();
            parse_item(&folder, &serde_json::from_str(json).unwrap())
        };
        let audio = r#""general":{"supportsaudioprocessing":true}"#;
        let mut items = vec![
            item("1", &format!(r#"{{"type":"Scene","file":"scene.json","tags":["Game"],{audio}}}"#), "{}"),
            item("2", r#"{"type":"scene","file":"scene.json"}"#, "function mediaPropertiesChanged(e){}"),
            item("3", r#"{"type":"scene","file":"scene.json"}"#, "{}"),
            item("4", &format!(r#"{{"type":"web","file":"index.html",{audio}}}"#), "{}"),
            item("5", r#"{"dependency":"1"}"#, "{}"),
            item("6", r#"{"dependency":"4"}"#, "{}"),
            item("7", &format!(r#"{{"type":"scene","file":"scene.json","tags":["Music"],{audio}}}"#), "{}"),
        ];
        // a package cut in the middle must not crash the scan
        std::fs::write(dir.join("3/scene.pkg"), b"\x08\0\0\0PKGV0018\xff\xff\xff\xff\x05").unwrap();
        assert!(packed_file(&dir.join("3/scene.pkg"), "scene.json").is_none());
        std::fs::remove_dir_all(&dir).unwrap();
        tag_music(&mut items);
        let tags: Vec<String> = items.iter().map(|w| w.tags.join(",")).collect();
        assert_eq!(tags, ["Game,Music", "Music", "", "", "Music", "", "Music"]);
        assert!(items[1].media && !items[1].audio);
    }
}
