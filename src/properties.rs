//! The properties a wallpaper's author lets users change: their values, labels and conditions, and how
//! they are passed to the engine.

use std::collections::{BTreeMap, HashMap};
use std::sync::OnceLock;

use regex::Regex;
use serde_json::Value;

use crate::library::{ById, Wallpaper, base, steam_roots};

const WE_LOCALE: &str = "steamapps/common/wallpaper_engine/locale/ui_en-us.json";
const EDITABLE_TYPES: [&str; 4] = ["slider", "color", "bool", "combo"];

// ───────────────────────────── values ─────────────────────────────

/// Default value of each property as an argument string: the author's value, then the preset's.
pub fn defaults(wp: &Wallpaper, by_id: &ById) -> BTreeMap<String, String> {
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
pub fn editable(wp: &Wallpaper, by_id: &ById) -> Vec<(String, Value)> {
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

/// Whether there is anything a user can change.
pub fn customizable(wp: &Wallpaper, by_id: &ById) -> bool {
    editable(wp, by_id)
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

// ───────────────────────────── labels ─────────────────────────────

/// The texts of Wallpaper Engine's own interface, which authors can refer to.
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

/// The label of a property, empty if it has none.
pub fn label_of(d: &Value) -> String {
    match d.get("text") {
        Some(Value::String(s)) => label(s),
        _ => String::new(),
    }
}

// ───────────────────────────── conditions ─────────────────────────────

/// Evaluate simple Wallpaper Engine conditions ('a.value == 1 && !b.value'). Unknown -> shown.
pub fn condition_met(condition: &str, values: &BTreeMap<String, String>) -> bool {
    if condition.trim().is_empty() {
        return true;
    }
    condition.split("||").any(|alt| alt.split("&&").all(|c| clause(c, values)))
}

/// One comparison. Anything it doesn't understand counts as met.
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

// ───────────────────────────── numbers as text ─────────────────────────────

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
    if f != 0.0 && (f.abs() < 1e-4 || f.abs() >= 1e16) {
        let s = format!("{f:e}");
        let (mantissa, exp) = s.split_once('e').unwrap_or((&s, "0"));
        let exp: i32 = exp.parse().unwrap_or(0);
        let sign = if exp < 0 { '-' } else { '+' };
        return format!("{mantissa}e{sign}{:02}", exp.abs());
    }
    if f == f.trunc() { format!("{f:.1}") } else { format!("{f}") }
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
