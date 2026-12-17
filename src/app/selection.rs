//! The selected wallpaper: the details panel and its animated preview.

use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use slint::{Image, SharedString};

use super::{App, with_app};
use crate::Details;
use crate::library::{self, ById, Wallpaper};
use crate::media::PreviewPlayer;

/// What the details panel shows: the file, and the player that animates it.
pub(super) struct Preview {
    file: Option<PathBuf>,
    _player: Option<PreviewPlayer>,
}

/// The paragraphs under the title: type, base wallpaper, music and tags.
fn description(wp: &Wallpaper, by_id: &ById) -> String {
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
    if let Some(info) = library::music_info(library::base(wp, by_id).unwrap_or(wp)) {
        lines.push(info.into());
    }
    if !wp.tags.is_empty() {
        lines.push(format!("Tags: {}", wp.tags.join(", ")));
    }
    lines.join("\n\n")
}

/// "Scene", or "Preset · scene" for a preset of a scene.
fn kind_label(wp: &Wallpaper, by_id: &ById) -> String {
    if wp.kind == "preset" {
        let base = wp.dependency.as_ref().and_then(|d| by_id.get(d));
        return base.map_or("Preset".into(), |b| format!("Preset · {}", b.kind));
    }
    let mut label = wp.kind.clone();
    if let Some(first) = label.get_mut(0..1) {
        first.make_ascii_uppercase();
    }
    label
}

impl App {
    pub fn select(self: &Rc<Self>, id: &str) {
        *self.selected.borrow_mut() = id.to_string();
        self.refresh_details();
    }

    pub(super) fn refresh_details(self: &Rc<Self>) {
        let Some(w) = self.win() else { return };
        let selected = self.selected.borrow().clone();
        w.set_selected_id(selected.as_str().into());
        let by_id = self.by_id.borrow();
        let Some(wp) = by_id.get(&selected) else {
            w.set_has_details(false);
            *self.preview.borrow_mut() = None;
            w.set_preview(Image::default());
            return;
        };
        let missing_base = library::base(wp, &by_id).is_none();
        let settings = self.settings.borrow();
        let changed = settings.property_overrides.get(&wp.id).map_or(0, |o| o.len())
            + settings.sizes.contains_key(&wp.id) as usize;
        w.set_details(Details {
            id: wp.id.as_str().into(),
            title: wp.title.as_str().into(),
            kind: kind_label(wp, &by_id).into(),
            info: description(wp, &by_id).into(),
            can_apply: library::can_run(wp, &by_id),
            apply_tip: if missing_base {
                "This preset's base wallpaper is not installed. Use the button below to get it.".into()
            } else if wp.kind == "application" {
                "Linux can't run Windows application wallpapers.".into()
            } else {
                SharedString::default()
            },
            can_customize: self.can_customize(wp, &by_id),
            customized: if changed > 0 { format!("{changed} changed").into() } else { SharedString::default() },
            missing_base,
            favorite: settings.is_favorite(&wp.id),
            running: self.running_id.borrow().as_deref() == Some(wp.id.as_str()),
        });
        w.set_has_details(true);
        self.show_preview(wp.preview.clone());
    }

    fn show_preview(self: &Rc<Self>, file: Option<PathBuf>) {
        if self.preview.borrow().as_ref().is_some_and(|p| p.file == file) {
            return;
        }
        *self.preview.borrow_mut() = None; // stops the previous animation
        let Some(w) = self.win() else { return };
        w.set_preview(Image::default());
        let player = match file.clone() {
            None => None,
            Some(file) if self.offline => {
                // Screenshot mode: show the first frame synchronously.
                let (tx, rx) = std::sync::mpsc::channel();
                let _player = PreviewPlayer::start(file, move |px| {
                    let _ = tx.send(px);
                });
                if let Ok(px) = rx.recv_timeout(Duration::from_secs(10)) {
                    w.set_preview(Image::from_rgb8(px));
                }
                None
            }
            Some(file) => {
                // Frames of an older preview can still be on their way; the number tells them apart.
                let generation = self.preview_generation.get() + 1;
                self.preview_generation.set(generation);
                Some(PreviewPlayer::start(file, move |px| {
                    with_app(move |app| {
                        if app.preview_generation.get() == generation
                            && let Some(w) = app.win()
                        {
                            w.set_preview(Image::from_rgb8(px));
                        }
                    });
                }))
            }
        };
        *self.preview.borrow_mut() = Some(Preview { file, _player: player });
    }
}
