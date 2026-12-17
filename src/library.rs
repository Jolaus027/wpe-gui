//! Wallpaper Engine Workshop items on disk: scanning, presets and their properties.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use regex::Regex;
use serde_json::{Map, Value};

use crate::settings::home;

const WORKSHOP_SUBDIR: &str = "steamapps/workshop/content/431960";
const WE_LOCALE: &str = "steamapps/common/wallpaper_engine/locale/ui_en-us.json";
const WORKSHOP_ACF: &str = "steamapps/workshop/appworkshop_431960.acf";
pub const EDITABLE_TYPES: [&str; 4] = ["slider", "color", "bool", "combo"];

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

/// Cheap fingerprint used by the periodic rescan; changes when items are added, removed or updated.
pub fn signature() -> Vec<(String, Option<i128>)> {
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

fn as_str(v: Option<&Value>) -> Option<String> {
    match v? {
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

pub fn parse_item(folder: &Path, data: &Value) -> Wallpaper {
    let id = folder.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let preview = as_str(data.get("preview")).map(|p| folder.join(p)).filter(|p| p.is_file());
    let dependency = as_str(data.get("dependency"));
    let kind = as_str(data.get("type"))
        .unwrap_or_else(|| if dependency.is_some() { "preset".into() } else { "unknown".into() })
        .to_lowercase();
    let obj = |v: Option<&Value>| v.and_then(Value::as_object).cloned().unwrap_or_default();
    let audio = data.pointer("/general/supportsaudioprocessing").and_then(Value::as_bool).unwrap_or(false);
    let media = kind == "scene"
        && as_str(data.get("file")).and_then(|f| packed_file(&folder.join(&f).with_extension("pkg"), &f)).is_some_and(
            |scene| {
                static EVENTS: OnceLock<regex::bytes::Regex> = OnceLock::new();
                EVENTS
                    .get_or_init(|| regex::bytes::Regex::new("mediaPropertiesChanged|mediaThumbnailChanged").unwrap())
                    .is_match(&scene)
            },
        );
    Wallpaper {
        title: as_str(data.get("title")).unwrap_or_else(|| id.clone()),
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

/// Python's str() of a JSON value (bools print as True/False), used for combo option values.
pub fn py_str(value: &Value) -> String {
    match value {
        Value::Bool(b) => if *b { "True".into() } else { "False".into() },
        Value::String(s) => s.clone(),
        Value::Number(n) => python_number(n),
        Value::Null => "None".into(),
        other => other.to_string(),
    }
}

/// Format a project.json value the way linux-wallpaperengine's --set-property parses it
/// (the same text Python's str() gives).
pub fn property_arg(value: &Value) -> Option<String> {
    match value {
        Value::Bool(b) => Some(if *b { "true" } else { "false" }.into()),
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(python_number(n)),
        _ => None,
    }
}

fn python_number(n: &serde_json::Number) -> String {
    if n.is_i64() || n.is_u64() {
        return n.to_string();
    }
    py_float(n.as_f64().unwrap_or(0.0))
}

/// Python's str() of a float: shortest round-trip digits, scientific below 1e-4 and from 1e16 ("1e-05").
pub fn py_float(f: f64) -> String {
    // Python's repr: shortest round-trip digits, scientific below 1e-4 and from 1e16 ("1e-05").
    if f != 0.0 && (f.abs() < 1e-4 || f.abs() >= 1e16) {
        let s = format!("{f:e}");
        let (mantissa, exp) = s.split_once('e').unwrap_or((&s, "0"));
        let exp: i32 = exp.parse().unwrap_or(0);
        let sign = if exp < 0 { '-' } else { '+' };
        return format!("{mantissa}e{sign}{:02}", exp.abs());
    }
    if f == f.trunc() { format!("{f:.1}") } else { format!("{f}") }
}

fn base<'a>(wp: &'a Wallpaper, by_id: &'a ById) -> Option<&'a Wallpaper> {
    match &wp.dependency {
        Some(dep) => by_id.get(dep),
        None => Some(wp),
    }
}

/// Default value of each property as an argument string: the author's value, then the preset's.
pub fn property_defaults(wp: &Wallpaper, by_id: &ById) -> BTreeMap<String, String> {
    let Some(base) = base(wp, by_id) else { return BTreeMap::new() };
    let mut values = BTreeMap::new();
    for (name, d) in &base.properties {
        if let Some(v) = d.get("value").and_then(property_arg) {
            values.insert(name.clone(), v);
        }
    }
    for (name, value) in &wp.preset {
        if base.properties.contains_key(name)
            && let Some(v) = property_arg(value)
        {
            values.insert(name.clone(), v);
        }
    }
    values
}

fn order_key(d: &Value) -> f64 {
    d.get("order").or_else(|| d.get("index")).and_then(Value::as_f64).unwrap_or(0.0)
}

/// [(name, definition)] of the settings a user can change, in the author's order.
pub fn editable_properties(wp: &Wallpaper, by_id: &ById) -> Vec<(String, Value)> {
    let Some(base) = base(wp, by_id) else { return Vec::new() };
    let mut items: Vec<(String, Value)> = base
        .properties
        .iter()
        .filter(|(_, d)| {
            let t = d.get("type").and_then(Value::as_str).unwrap_or("");
            EDITABLE_TYPES.contains(&t) || t == "text"
        })
        .map(|(n, d)| (n.clone(), d.clone()))
        .collect();
    items.sort_by(|a, b| order_key(&a.1).partial_cmp(&order_key(&b.1)).unwrap_or(std::cmp::Ordering::Equal));
    items
}

pub fn customizable(wp: &Wallpaper, by_id: &ById) -> bool {
    editable_properties(wp, by_id)
        .iter()
        .any(|(_, d)| EDITABLE_TYPES.contains(&d.get("type").and_then(Value::as_str).unwrap_or("")))
}

/// (background id, --set-property values), or None if a preset's base is missing.
pub fn launch_spec(
    wp: &Wallpaper,
    by_id: &ById,
    overrides: Option<&BTreeMap<String, String>>,
) -> Option<(String, Vec<String>)> {
    let base = base(wp, by_id)?;
    // Insertion order matters only for readability of the command line; keep the preset's order.
    let mut values: Vec<(String, String)> = Vec::new();
    let put = |k: &str, v: String, values: &mut Vec<(String, String)>| {
        if let Some(slot) = values.iter_mut().find(|(n, _)| n == k) {
            slot.1 = v;
        } else {
            values.push((k.to_string(), v));
        }
    };
    for (name, value) in &wp.preset {
        if base.properties.contains_key(name)
            && let Some(v) = property_arg(value)
        {
            put(name, v, &mut values);
        }
    }
    if let Some(o) = overrides {
        for (k, v) in o {
            if base.properties.contains_key(k) {
                put(k, v.clone(), &mut values);
            }
        }
    }
    Some((base.id.clone(), values.into_iter().map(|(k, v)| format!("{k}={v}")).collect()))
}

fn translations() -> &'static HashMap<String, String> {
    static T: OnceLock<HashMap<String, String>> = OnceLock::new();
    T.get_or_init(|| {
        for root in steam_roots() {
            if let Ok(text) = std::fs::read_to_string(root.join(WE_LOCALE))
                && let Ok(map) = serde_json::from_str::<HashMap<String, Value>>(&text)
            {
                return map.into_iter().filter_map(|(k, v)| v.as_str().map(|s| (k, s.to_string()))).collect();
            }
        }
        HashMap::new()
    })
}

/// Human-readable label: translate Wallpaper Engine 'ui_…' keys and strip HTML.
pub fn label(text: &str) -> String {
    static TAG: OnceLock<Regex> = OnceLock::new();
    let tag = TAG.get_or_init(|| Regex::new(r"<[^>]+>").unwrap());
    let text = translations().get(text).map(String::as_str).unwrap_or(text);
    let stripped = tag.replace_all(text, " ");
    html_escape::decode_html_entities(&stripped).trim().to_string()
}

pub fn label_of(d: &Value) -> String {
    match d.get("text") {
        Some(Value::String(s)) => label(s),
        _ => String::new(),
    }
}

/// Evaluate simple Wallpaper Engine conditions ('a.value == 1 && !b.value'). Unknown -> shown.
pub fn condition_met(condition: &str, values: &BTreeMap<String, String>) -> bool {
    if condition.trim().is_empty() {
        return true;
    }
    condition.split("||").any(|alt| alt.split("&&").all(|c| clause(c, values)))
}

fn clause(clause: &str, values: &BTreeMap<String, String>) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"^\s*(!?)\s*(\w+)\.value\s*(==|!=)?\s*(.*?)\s*$").unwrap());
    let c = clause.trim().trim_matches(|ch| ch == '(' || ch == ')');
    let Some(m) = re.captures(c) else { return true };
    let name = &m[2];
    let Some(actual) = values.get(name) else { return true };
    let negate = !m[1].is_empty();
    let Some(op) = m.get(3) else {
        let truthy = !matches!(actual.as_str(), "false" | "0" | "");
        return truthy != negate;
    };
    let as_number = |s: &str| -> String {
        match s {
            "true" => "1".into(),
            "false" => "0".into(),
            other => other.into(),
        }
    };
    let literal = m[4].trim_matches(|ch| ch == '\'' || ch == '"');
    let expected = as_number(literal);
    let actual = as_number(actual);
    let equal = match (expected.parse::<f64>(), actual.parse::<f64>()) {
        (Ok(a), Ok(b)) => a == b,
        _ => expected == actual,
    };
    (equal == (op.as_str() == "==")) != negate
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vals(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect()
    }

    #[test]
    fn conditions() {
        let v = vals(&[("a", "true"), ("b", "0"), ("c", "x"), ("n", "1.0")]);
        assert!(condition_met("", &v));
        assert!(condition_met("a.value", &v));
        assert!(!condition_met("b.value", &v));
        assert!(condition_met("!b.value", &v));
        assert!(!condition_met("!a.value", &v));
        assert!(condition_met("a.value == true && b.value == false", &v));
        assert!(condition_met("a.value == 1", &v));
        assert!(condition_met("c.value == 'x'", &v));
        assert!(condition_met("c.value != \"y\"", &v));
        assert!(condition_met("n.value == 1", &v));
        assert!(!condition_met("b.value || c.value == 'z'", &v));
        assert!(condition_met("b.value || c.value == 'x'", &v));
        assert!(condition_met("unknown.value == 3", &v));
        assert!(condition_met("weird stuff", &v));
    }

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

    #[test]
    fn numbers_like_python() {
        let n = |s: &str| property_arg(&serde_json::from_str(s).unwrap()).unwrap();
        assert_eq!(n("1"), "1");
        assert_eq!(n("1.0"), "1.0");
        assert_eq!(n("0.5"), "0.5");
        assert_eq!(n("true"), "true");
        assert_eq!(n("\"0.2 0.3 0.4\""), "0.2 0.3 0.4");
        assert_eq!(n("0.30000000000000004"), "0.30000000000000004");
        assert_eq!(n("0.00001"), "1e-05");
        assert_eq!(n("2.5e20"), "2.5e+20");
        assert_eq!(n("-3.0"), "-3.0");
        assert_eq!(n("0.0"), "0.0");
        assert!(property_arg(&serde_json::from_str("null").unwrap()).is_none());
    }
}
