//! The Library page: finding the wallpapers, filtering them and showing them as tiles.

use std::cell::RefCell;
use std::collections::HashSet;
use std::path::PathBuf;
use std::rc::Rc;

use slint::{Image, Model, ModelRc, SharedString, VecModel};

use super::{App, with_app};
use crate::library::{self, ById, Wallpaper};
use crate::{MainWindow, Tile};
use crate::{engine, media, properties, steam};

/// What the user typed and chose above the tiles.
struct Filter {
    favorites_only: bool,
    search: String,
    kind: Option<String>,
    tag: Option<String>,
}

impl Filter {
    /// Whether the search text is in any of these, ignoring case.
    fn finds<'a>(&self, texts: impl IntoIterator<Item = &'a str>) -> bool {
        let texts: Vec<&str> = texts.into_iter().collect();
        texts.join(" ").to_lowercase().contains(&self.search)
    }
}

/// The chosen value of a filter list, where index 0 means "all".
fn chosen(values: &RefCell<Vec<String>>, index: i32) -> Option<String> {
    values.borrow().get((index as usize).wrapping_sub(1)).cloned()
}

/// Replace the values of a filter list. Returns the labels to show and the index that keeps the choice.
fn replace_values(
    current: &RefCell<Vec<String>>,
    index: i32,
    values: Vec<String>,
    all: &str,
    label: impl Fn(&str) -> String,
) -> (ModelRc<SharedString>, i32) {
    let choice = chosen(current, index);
    let labels = std::iter::once(all.into()).chain(values.iter().map(|v| label(v).into()));
    let model = ModelRc::new(VecModel::from_iter(labels));
    let index = choice.and_then(|c| values.iter().position(|v| *v == c)).map_or(0, |i| i as i32 + 1);
    *current.borrow_mut() = values;
    (model, index)
}

fn capitalize(s: &str) -> String {
    let mut c = s.chars();
    c.next().map(|f| f.to_uppercase().collect::<String>() + &c.as_str().to_lowercase()).unwrap_or_default()
}

impl App {
    pub(super) fn load_items(&self) {
        let items = library::scan();
        *self.by_id.borrow_mut() = library::by_id(&items);
        *self.items.borrow_mut() = items;
    }

    /// Read the library again if anything changed on disk, and update the window.
    pub(super) fn rescan(self: &Rc<Self>) {
        let sig = library::signature();
        if self.signature.borrow().as_ref() == Some(&sig) {
            return;
        }
        *self.signature.borrow_mut() = Some(sig);
        self.load_items();
        self.find_pending();
        if !self.offline {
            self.request_pending_details();
            self.prune_thumbnails();
        }
        self.refill_filters();
        let selected = self.selected.borrow().clone();
        if !selected.is_empty() && !self.by_id.borrow().contains_key(&selected) {
            self.selected.borrow_mut().clear();
        }
        self.refresh_details();
    }

    /// Subscribed items that Steam has not downloaded yet.
    fn find_pending(&self) {
        let by_id = self.by_id.borrow();
        *self.pending.borrow_mut() = library::subscribed_ids()
            .into_iter()
            .filter(|id| !by_id.contains_key(id))
            .map(|id| {
                let title = self.details.title(&id).unwrap_or_else(|| format!("Workshop item {id}"));
                (id, title)
            })
            .collect();
    }

    fn request_pending_details(&self) {
        let ids: Vec<String> = self.pending.borrow().iter().map(|(id, _)| id.clone()).collect();
        self.details.request(&ids, || {
            with_app(|app| {
                *app.signature.borrow_mut() = None; // titles/previews arrived: rebuild the pending tiles
                app.rescan();
            })
        });
    }

    /// Delete cached thumbnails of wallpapers that are gone.
    fn prune_thumbnails(&self) {
        let mut keep: Vec<PathBuf> = self.items.borrow().iter().filter_map(|w| w.preview.clone()).collect();
        keep.extend(self.pending.borrow().iter().filter_map(|(id, _)| self.details.preview(id)));
        self.worker.run(move || media::prune_thumbnails(&keep));
    }

    /// The type that decides how it runs: a preset has the one of its base.
    fn effective_type(&self, wp: &Wallpaper) -> String {
        library::base(wp, &self.by_id.borrow()).unwrap_or(wp).kind.clone()
    }

    fn refill_filters(self: &Rc<Self>) {
        let Some(w) = self.win() else { return };
        let (types, tags) = {
            let items = self.items.borrow();
            let mut types: Vec<String> =
                items.iter().flat_map(|wp| [wp.kind.clone(), self.effective_type(wp)]).collect();
            types.sort();
            types.dedup();
            let mut tags: Vec<String> = items.iter().flat_map(|wp| wp.tags.clone()).collect();
            tags.sort_by_key(|t| t.to_lowercase());
            tags.dedup();
            (types, tags)
        };
        let (options, index) = replace_values(&self.type_values, w.get_type_index(), types, "All types", capitalize);
        w.set_type_options(options);
        w.set_type_index(index);
        let (options, index) = replace_values(&self.tag_values, w.get_tag_index(), tags, "All tags", str::to_string);
        w.set_tag_options(options);
        w.set_tag_index(index);
        self.apply_filter();
    }

    fn filter(&self, w: &MainWindow) -> Filter {
        Filter {
            favorites_only: w.get_favorites_only(),
            search: w.get_search().trim().to_lowercase(),
            kind: chosen(&self.type_values, w.get_type_index()),
            tag: chosen(&self.tag_values, w.get_tag_index()),
        }
    }

    fn matches(&self, wp: &Wallpaper, bases: &HashSet<String>, filter: &Filter) -> bool {
        let s = self.settings.borrow();
        let texts = [&wp.title, &wp.id].into_iter().chain(&wp.tags).map(String::as_str);
        (s.show_preset_bases || !bases.contains(&wp.id))
            && (!filter.favorites_only || s.is_favorite(&wp.id))
            && filter.finds(texts)
            && filter.kind.as_ref().is_none_or(|k| *k == wp.kind || *k == self.effective_type(wp))
            && filter.tag.as_ref().is_none_or(|t| wp.tags.contains(t))
    }

    /// Rebuild the visible tiles from the items and the current filters.
    pub(super) fn apply_filter(self: &Rc<Self>) {
        let Some(w) = self.win() else { return };
        let filter = self.filter(&w);
        let items = self.items.borrow();
        let pending = self.pending.borrow();
        // Bases only exist to run presets; they are hidden unless the user opts in (Settings).
        let bases: HashSet<String> = items.iter().filter_map(|w| w.dependency.clone()).collect();
        let mut tiles = Vec::new();
        let mut previews = Vec::new();
        for wp in items.iter().filter(|wp| self.matches(wp, &bases, &filter)) {
            tiles.push(self.tile_for(wp));
            previews.push(wp.preview.clone());
        }
        // Items that are still downloading have no type and tags yet, and can't be favorites.
        if !filter.favorites_only && filter.kind.is_none() && filter.tag.is_none() {
            for (id, title) in pending.iter().filter(|(id, title)| filter.finds([title.as_str(), id.as_str()])) {
                let preview = self.details.preview(id);
                tiles.push(self.pending_tile(id, title, preview.as_ref()));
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
        *self.tile_previews.borrow_mut() = previews;
        self.tiles.set_vec(tiles);
    }

    pub(super) fn can_customize(&self, wp: &Wallpaper, by_id: &ById) -> bool {
        library::can_run(wp, by_id) && (engine::can_resize() || properties::customizable(wp, by_id))
    }

    fn tile_for(self: &Rc<Self>, wp: &Wallpaper) -> Tile {
        let by_id = self.by_id.borrow();
        let mut tip = format!("{}\n{} · {}", wp.title, wp.id, wp.kind);
        if !wp.tags.is_empty() {
            tip += &format!("\nTags: {}", wp.tags.join(", "));
        }
        let missing_base = library::base(wp, &by_id).is_none();
        if missing_base {
            let base = wp.dependency.as_deref().unwrap_or_default();
            tip += &format!("\n⚠ Needs base wallpaper {base}, which is not installed.");
        }
        Tile {
            id: wp.id.as_str().into(),
            title: wp.title.as_str().into(),
            thumb: self.thumb(wp.preview.as_ref()),
            favorite: self.settings.borrow().is_favorite(&wp.id),
            running: self.running_id.borrow().as_deref() == Some(wp.id.as_str()),
            pending: false,
            warning: missing_base,
            can_apply: library::can_run(wp, &by_id),
            can_customize: self.can_customize(wp, &by_id),
            tip: tip.into(),
        }
    }

    fn pending_tile(self: &Rc<Self>, id: &str, title: &str, preview: Option<&PathBuf>) -> Tile {
        Tile {
            id: id.into(),
            title: title.into(),
            thumb: self.thumb(preview),
            pending: true,
            tip: format!("{title}\n{id}\nSubscribed. Waiting for Steam to download it.").into(),
            ..Default::default()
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
        for (i, p) in self.tile_previews.borrow().iter().enumerate() {
            if p.as_ref() == Some(&path)
                && let Some(mut tile) = self.tiles.row_data(i)
            {
                tile.thumb = img.clone();
                self.tiles.set_row_data(i, tile);
            }
        }
    }

    /// Change tiles in place; `change` returns whether it changed the tile.
    fn update_tiles(&self, change: impl Fn(&mut Tile) -> bool) {
        for i in 0..self.tiles.row_count() {
            if let Some(mut tile) = self.tiles.row_data(i)
                && change(&mut tile)
            {
                self.tiles.set_row_data(i, tile);
            }
        }
    }

    pub(super) fn refresh_tiles_running(&self) {
        let running = self.running_id.borrow().clone();
        self.update_tiles(|tile| {
            let now = running.as_deref() == Some(tile.id.as_str());
            std::mem::replace(&mut tile.running, now) != now
        });
    }

    pub(super) fn toggle_favorite(self: &Rc<Self>, id: &str) {
        self.settings.borrow_mut().toggle_favorite(id);
        let favorite = self.settings.borrow().is_favorite(id);
        if self.win().is_some_and(|w| w.get_favorites_only()) {
            self.apply_filter();
        } else {
            self.update_tiles(|tile| {
                let found = tile.id == id;
                if found {
                    tile.favorite = favorite;
                }
                found
            });
        }
        self.refresh_details();
    }

    pub(super) fn remove(&self, id: &str) {
        // Deleting the folder alone is pointless: Steam re-downloads subscribed items. Unsubscribing
        // on the item's page makes Steam delete it, and the periodic rescan then drops it here.
        let msg = {
            let items = self.items.borrow();
            let Some(wp) = items.iter().find(|w| w.id == id) else { return };
            let mut msg = format!(
                "Press \"Unsubscribe\" on the page Steam just opened to remove \"{}\". \
                 It disappears from the Library once Steam deletes it.",
                wp.title
            );
            let dependents: Vec<&str> =
                items.iter().filter(|p| p.dependency.as_deref() == Some(id)).map(|p| p.title.as_str()).collect();
            if !dependents.is_empty() {
                msg += &format!(" Warning: these presets need it and will stop working: {}.", dependents.join(", "));
            }
            msg
        };
        steam::open(&steam::item_url(id));
        self.toast(&msg, 10);
    }
}
