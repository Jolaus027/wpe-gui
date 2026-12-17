//! The Customize panel: the settings a wallpaper's author offers, its size, and the color picker.

use std::collections::BTreeMap;
use std::rc::Rc;
use std::time::Duration;

use serde_json::{Value, json};
use slint::{Model, ModelRc, SharedString, VecModel};

use super::App;
use super::color::{hex_of, hsv_to_rgb, parse_rgb, rgb_to_hsv};
use crate::library::{ById, Wallpaper};
use crate::settings::Settings;
use crate::{PropRow, engine, properties};

const MAX_HEADER_LENGTH: usize = 60; // longer "text" properties are author notes and credits, not headers

/// Name of the row that sets the wallpaper's size; not a property of the wallpaper itself.
const SIZE_ROW: &str = "wpe-gui:size";

/// One line of the panel: a property of the wallpaper, or a header.
struct Row {
    name: String,
    definition: Value,
    kind: String,
    title: String,
}

impl Row {
    fn size() -> Row {
        Row {
            name: SIZE_ROW.into(),
            definition: json!({"type": "slider", "min": 20, "max": 200, "step": 5}),
            kind: "slider".into(),
            title: "Size on screen (%)".into(),
        }
    }

    /// None for notes of the author, which are not shown.
    fn property(name: String, definition: Value) -> Option<Row> {
        let kind = definition.get("type").and_then(Value::as_str).unwrap_or("").to_string();
        let text = properties::label_of(&definition);
        if kind == "text" {
            let header = !text.is_empty() && text.chars().count() <= MAX_HEADER_LENGTH;
            return header.then(|| Row { name, definition, kind: "header".into(), title: text });
        }
        let title = if text.is_empty() { name.clone() } else { text };
        Some(Row { name, definition, kind, title })
    }

    fn condition(&self) -> &str {
        self.definition.get("condition").and_then(Value::as_str).unwrap_or("")
    }

    /// The row as the window shows it.
    fn view(&self, value: &str) -> PropRow {
        let mut row = PropRow {
            name: self.name.as_str().into(),
            kind: self.kind.as_str().into(),
            title: self.title.as_str().into(),
            value: value.into(),
            ..Default::default()
        };
        match self.kind.as_str() {
            "slider" => {
                let slider = Slider::of(&self.definition);
                row.minimum = slider.low as f32;
                row.maximum = slider.high as f32;
                row.step = slider.step as f32;
                row.number = slider.snap(value) as f32;
            }
            "combo" => {
                let options = combo_options(&self.definition);
                row.option_index = options.iter().position(|(_, v)| *v == value).unwrap_or(0) as i32;
                row.options = ModelRc::new(VecModel::from_iter(options.iter().map(|(l, _)| SharedString::from(l))));
            }
            "color" => row.color = parse_rgb(value),
            _ => {}
        }
        row
    }
}

/// The wallpaper that is being customized.
pub(super) struct Customize {
    wp_id: String,
    defaults: BTreeMap<String, String>,
    overrides: BTreeMap<String, String>,
    /// every editable row in the author's order
    rows: Vec<Row>,
    /// names of the rows that are visible now
    shown: Vec<String>,
    /// the property the color picker is open for
    picking: Option<String>,
}

impl Customize {
    fn new(wp: &Wallpaper, by_id: &ById, settings: &Settings) -> Customize {
        let mut defaults = properties::defaults(wp, by_id);
        let mut overrides = settings.property_overrides.get(&wp.id).cloned().unwrap_or_default();
        let mut rows = Vec::new();
        if engine::can_resize() {
            rows.push(Row::size());
            defaults.insert(SIZE_ROW.into(), "100".into());
            if let Some(size) = settings.sizes.get(&wp.id) {
                overrides.insert(SIZE_ROW.into(), size.to_string());
            }
        }
        rows.extend(properties::editable(wp, by_id).into_iter().filter_map(|(name, d)| Row::property(name, d)));
        Customize { wp_id: wp.id.clone(), defaults, overrides, rows, shown: Vec::new(), picking: None }
    }

    fn value(&self, name: &str) -> &str {
        self.overrides.get(name).or_else(|| self.defaults.get(name)).map_or("", String::as_str)
    }

    fn row(&self, name: &str) -> Option<&Row> {
        self.rows.iter().find(|r| r.name == name)
    }

    fn view(&self, row: &Row) -> PropRow {
        row.view(self.value(&row.name))
    }

    /// Names of the rows whose conditions are met by the current values.
    fn visible(&self) -> Vec<String> {
        let values: BTreeMap<String, String> =
            self.defaults.keys().map(|name| (name.clone(), self.value(name).to_string())).collect();
        self.rows
            .iter()
            .filter(|r| properties::condition_met(r.condition(), &values))
            .map(|r| r.name.clone())
            .collect()
    }

    /// Only values that differ from the default are kept.
    fn set(&mut self, name: String, value: String) {
        if self.defaults.get(&name) == Some(&value) {
            self.overrides.remove(&name);
        } else {
            self.overrides.insert(name, value);
        }
    }

    fn store(&self, settings: &mut Settings) {
        let id = self.wp_id.clone();
        let mut properties = self.overrides.clone();
        match properties.remove(SIZE_ROW).and_then(|v| v.parse().ok()) {
            Some(size) => settings.sizes.insert(id.clone(), size),
            None => settings.sizes.remove(&id),
        };
        if properties.is_empty() {
            settings.property_overrides.remove(&id);
        } else {
            settings.property_overrides.insert(id, properties);
        }
        settings.save();
    }
}

impl App {
    pub fn open_customize(self: &Rc<Self>, id: &str) {
        let Some(w) = self.win() else { return };
        {
            let by_id = self.by_id.borrow();
            let Some(wp) = by_id.get(id) else { return };
            w.set_customize_title(wp.title.as_str().into());
            *self.customize.borrow_mut() = Some(Customize::new(wp, &by_id, &self.settings.borrow()));
        }
        self.refresh_property_rows(true);
        w.set_picker_open(false);
        w.set_customize_open(true);
    }

    pub(super) fn close_customize(&self) {
        *self.customize.borrow_mut() = None;
        if let Some(w) = self.win() {
            w.set_picker_open(false);
            w.set_customize_open(false);
            w.set_prop_rows(ModelRc::default());
        }
    }

    /// Recompute which rows are visible (conditions) and update the model.
    fn refresh_property_rows(&self, rebuild: bool) {
        let Some(w) = self.win() else { return };
        let mut guard = self.customize.borrow_mut();
        let Some(c) = guard.as_mut() else { return };
        let shown = c.visible();
        if rebuild || shown != c.shown {
            let rows = c.rows.iter().filter(|r| shown.contains(&r.name)).map(|r| c.view(r));
            w.set_prop_rows(ModelRc::new(VecModel::from_iter(rows)));
            c.shown = shown;
        } else {
            // Same rows: update values in place so sliders and the scroll position stay put.
            let model = w.get_prop_rows();
            for (i, old) in model.iter().enumerate() {
                if let Some(new) = c.row(&old.name).map(|r| c.view(r))
                    && new.value != old.value
                {
                    model.set_row_data(i, new);
                }
            }
        }
        w.set_customize_changed(!c.overrides.is_empty());
    }

    pub(super) fn slider_text(&self, name: &str, v: f32) -> String {
        let guard = self.customize.borrow();
        let row = guard.as_ref().and_then(|c| c.row(name));
        row.map(|r| Slider::of(&r.definition).text(v as f64)).unwrap_or_default()
    }

    pub(super) fn property_set(self: &Rc<Self>, name: &str, value: &str) {
        let value = {
            let guard = self.customize.borrow();
            let Some(row) = guard.as_ref().and_then(|c| c.row(name)) else { return };
            if row.kind == "combo" {
                // The view reports the chosen index; store the option's value.
                let index: usize = value.parse().unwrap_or(0);
                combo_options(&row.definition).get(index).map(|(_, v)| v.clone()).unwrap_or_default()
            } else {
                value.to_string()
            }
        };
        self.change_properties(|c| c.set(name.to_string(), value));
    }

    pub(super) fn reset_properties(self: &Rc<Self>) {
        self.change_properties(|c| c.overrides.clear());
        self.refresh_property_rows(true);
    }

    /// Change the values, save them and show the result.
    fn change_properties(self: &Rc<Self>, change: impl FnOnce(&mut Customize)) {
        let id = {
            let mut guard = self.customize.borrow_mut();
            let Some(c) = guard.as_mut() else { return };
            change(c);
            c.store(&mut self.settings.borrow_mut());
            c.wp_id.clone()
        };
        self.refresh_property_rows(false);
        self.refresh_details();
        // A running wallpaper must restart to pick up changed settings; wait for edits to settle.
        if !self.offline && id == self.settings.borrow().last_wallpaper && engine::running_background_id().is_some() {
            self.after(&self.restart_timer, Duration::from_millis(700), |app| app.apply_last());
        }
    }

    // ───────────────────────────── color picker ─────────────────────────────

    pub(super) fn open_picker(&self, name: &str) {
        let Some(w) = self.win() else { return };
        let mut guard = self.customize.borrow_mut();
        let Some(c) = guard.as_mut() else { return };
        let Some(row) = c.row(name) else { return };
        let color = parse_rgb(c.value(name));
        w.set_picker_title(row.title.as_str().into());
        w.set_picker_original(color);
        self.set_picker_color(color.red(), color.green(), color.blue());
        w.set_picker_hex(hex_of(color.red(), color.green(), color.blue()).into());
        c.picking = Some(name.to_string());
        w.set_picker_open(true);
    }

    fn set_picker_color(&self, r: u8, g: u8, b: u8) {
        let Some(w) = self.win() else { return };
        let (h, s, v) = rgb_to_hsv(r, g, b);
        w.set_picker_hue(h);
        w.set_picker_sat(s);
        w.set_picker_val(v);
    }

    pub(super) fn picker_hsv_changed(&self) {
        let Some(w) = self.win() else { return };
        let (r, g, b) = hsv_to_rgb(w.get_picker_hue(), w.get_picker_sat(), w.get_picker_val());
        w.set_picker_hex(hex_of(r, g, b).into());
    }

    pub(super) fn picker_hex(&self, text: &str) {
        let hex = text.trim().trim_start_matches('#');
        if hex.len() == 6
            && let Ok(n) = u32::from_str_radix(hex, 16)
        {
            self.set_picker_color((n >> 16) as u8, (n >> 8) as u8, n as u8);
        }
    }

    pub(super) fn picker_accept(self: &Rc<Self>) {
        let Some(w) = self.win() else { return };
        w.set_picker_open(false);
        let Some(name) = self.customize.borrow_mut().as_mut().and_then(|c| c.picking.take()) else { return };
        let (r, g, b) = hsv_to_rgb(w.get_picker_hue(), w.get_picker_sat(), w.get_picker_val());
        let value = format!("{:.4} {:.4} {:.4}", r as f64 / 255.0, g as f64 / 255.0, b as f64 / 255.0);
        self.change_properties(|c| c.set(name, value));
    }
}

/// The range of a slider property and how its values are written.
struct Slider {
    low: f64,
    high: f64,
    step: f64,
    fraction: bool,
    precision: i32,
}

impl Slider {
    fn of(d: &Value) -> Slider {
        let num = |k: &str, default: f64| d.get(k).and_then(Value::as_f64).unwrap_or(default);
        let low = num("min", 0.0);
        let high = num("max", 1.0);
        let fraction = d.get("fraction").is_some_and(|f| f.as_bool().unwrap_or(f.as_f64().is_some_and(|n| n != 0.0)));
        let default_step = if fraction { (high - low) / 100.0 } else { 1.0 };
        let mut step = d.get("step").and_then(Value::as_f64).filter(|s| *s != 0.0).unwrap_or(default_step);
        if step == 0.0 || !step.is_finite() {
            step = 1.0;
        }
        Slider { low, high, step, fraction, precision: num("precision", 3.0) as i32 }
    }

    /// The slider position closest to a stored value.
    fn snap(&self, value: &str) -> f64 {
        let steps = value.trim().parse::<f64>().map_or(0.0, |v| ((v - self.low) / self.step).round_ties_even());
        self.low + steps * self.step
    }

    /// The value at slider position v, snapped to the step and formatted like the Python version.
    fn text(&self, v: f64) -> String {
        let i = ((v - self.low) / self.step).round_ties_even().clamp(0.0, ((self.high - self.low) / self.step).round().max(1.0));
        let value = self.low + i * self.step;
        if self.fraction {
            let p = 10f64.powi(self.precision.clamp(0, 12));
            properties::py_float((value * p).round_ties_even() / p)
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
                    let value = properties::py_str(o.get("value").unwrap_or(&Value::Null));
                    let label = properties::label(&properties::py_str(o.get("label").unwrap_or(&Value::String(String::new()))));
                    (if label.is_empty() { value.clone() } else { label }, value)
                })
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slider_text_like_python() {
        let frac: Value = json!({"min": 0, "max": 1, "fraction": true, "precision": 2});
        let s = Slider::of(&frac);
        assert_eq!(s.text(0.3), "0.3");
        assert_eq!(s.text(1.0), "1.0");
        assert_eq!(s.text(0.0), "0.0");
        let int: Value = json!({"min": 0, "max": 100});
        assert_eq!(Slider::of(&int).text(42.4), "42");
    }
}
