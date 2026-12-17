//! Preview images: cached grid thumbnails and the animated preview of the selected wallpaper.
//! All decoding happens on worker threads; the UI thread only receives finished pixel buffers.

use std::hash::{Hash, Hasher};
use std::io::BufReader;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use image::codecs::gif::GifDecoder;
use image::imageops::FilterType;
use image::{AnimationDecoder, DynamicImage, ImageReader, RgbImage, RgbaImage};
use slint::{Rgb8Pixel, SharedPixelBuffer};

use crate::settings::cache_dir;

pub const THUMB_W: u32 = 384;
pub const THUMB_H: u32 = 216;
/// The detail preview is scaled to fit this box (it is shown at about 480 px wide).
const PREVIEW_W: u32 = 720;
const PREVIEW_H: u32 = 405;
/// Decoded animation frames are kept for replay up to this size; bigger GIFs are decoded on the fly.
const FRAME_CACHE_BYTES: usize = 48 << 20;

pub type Pixels = SharedPixelBuffer<Rgb8Pixel>;

fn is_gif(path: &Path) -> bool {
    path.extension().is_some_and(|e| e.eq_ignore_ascii_case("gif"))
}

fn to_pixels(img: &RgbImage) -> Pixels {
    SharedPixelBuffer::clone_from_slice(img.as_raw(), img.width(), img.height())
}

fn gif_frames(path: &Path) -> Option<image::Frames<'static>> {
    let file = std::fs::File::open(path).ok()?;
    let decoder = GifDecoder::new(BufReader::new(file)).ok()?;
    Some(decoder.into_frames())
}

/// Many previews fade in from black, so frame 0 makes a useless thumbnail; take one a third in.
fn gif_thumbnail_frame(path: &Path) -> Option<RgbaImage> {
    let count = gif_frames(path)?.take_while(Result::is_ok).count();
    let frame = gif_frames(path)?.nth(count / 3)?.ok()?;
    Some(frame.into_buffer())
}

fn load_image(path: &Path) -> Option<DynamicImage> {
    if is_gif(path) {
        return gif_thumbnail_frame(path).map(DynamicImage::ImageRgba8);
    }
    ImageReader::open(path).ok()?.with_guessed_format().ok()?.decode().ok()
}

/// Crop to 16:9 so square and wide previews fill tiles the same way.
fn crop_16_9(img: &DynamicImage) -> RgbImage {
    let scaled = img.resize_to_fill(THUMB_W, THUMB_H, FilterType::Triangle);
    scaled.to_rgb8()
}

fn thumb_cache_file(path: &Path) -> Option<PathBuf> {
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::metadata(path).ok()?;
    let mut h = std::collections::hash_map::DefaultHasher::new();
    path.hash(&mut h);
    meta.mtime().hash(&mut h);
    meta.mtime_nsec().hash(&mut h);
    meta.len().hash(&mut h);
    Some(cache_dir().join("thumbs").join(format!("{:016x}-{THUMB_W}.png", h.finish())))
}

/// A thumbnail for a preview file: from the disk cache, or decoded and then cached.
pub fn thumbnail(path: &Path) -> Option<Pixels> {
    let cached = thumb_cache_file(path)?;
    if let Ok(img) = image::open(&cached)
        && img.width() == THUMB_W
        && img.height() == THUMB_H
    {
        return Some(to_pixels(&img.to_rgb8()));
    }
    let thumb = crop_16_9(&load_image(path)?);
    if let Some(dir) = cached.parent() {
        let _ = std::fs::create_dir_all(dir);
        let tmp = cached.with_extension("tmp");
        if thumb.save_with_format(&tmp, image::ImageFormat::Png).is_ok() {
            let _ = std::fs::rename(&tmp, &cached);
        }
    }
    Some(to_pixels(&thumb))
}

/// Delete cached thumbnails that no current preview uses (called after a scan).
pub fn prune_thumbnails(keep: &[PathBuf]) {
    let wanted: std::collections::HashSet<PathBuf> = keep.iter().filter_map(|p| thumb_cache_file(p)).collect();
    let Ok(entries) = std::fs::read_dir(cache_dir().join("thumbs")) else { return };
    for e in entries.flatten() {
        if !wanted.contains(&e.path()) {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

/// Runs jobs one after another on a single low-priority worker thread.
pub struct Worker {
    tx: mpsc::Sender<Box<dyn FnOnce() + Send>>,
}

impl Worker {
    pub fn new(name: &str) -> Worker {
        let (tx, rx) = mpsc::channel::<Box<dyn FnOnce() + Send>>();
        std::thread::Builder::new()
            .name(name.into())
            .spawn(move || {
                // Thumbnails are background work: never compete with a game or the wallpaper itself.
                unsafe {
                    libc::setpriority(libc::PRIO_PROCESS, 0, 10);
                }
                for job in rx {
                    job();
                }
            })
            .expect("spawn worker thread");
        Worker { tx }
    }

    pub fn run(&self, job: impl FnOnce() + Send + 'static) {
        let _ = self.tx.send(Box::new(job));
    }
}

fn fit(img: &RgbaImage) -> RgbImage {
    let (w, h) = (img.width(), img.height());
    let scale = (PREVIEW_W as f32 / w as f32).min(PREVIEW_H as f32 / h as f32).min(1.0);
    let rgb = DynamicImage::ImageRgba8(img.clone()).to_rgb8();
    if scale >= 1.0 {
        return rgb;
    }
    let (nw, nh) = (((w as f32 * scale).round() as u32).max(1), ((h as f32 * scale).round() as u32).max(1));
    image::imageops::resize(&rgb, nw, nh, FilterType::Triangle)
}

/// Shows a preview file: a still image once, or a GIF as an animation until it is cancelled.
/// `show` is called from the worker thread for every frame.
pub struct PreviewPlayer {
    cancel: Arc<AtomicBool>,
}

impl PreviewPlayer {
    pub fn start(path: PathBuf, show: impl Fn(Pixels) + Send + 'static) -> PreviewPlayer {
        let cancel = Arc::new(AtomicBool::new(false));
        let stop = cancel.clone();
        let _ = std::thread::Builder::new().name("preview".into()).spawn(move || {
            unsafe {
                libc::setpriority(libc::PRIO_PROCESS, 0, 10);
            }
            if is_gif(&path) {
                play_gif(&path, &stop, &show);
            } else if let Ok(img) = ImageReader::open(&path).and_then(|r| r.with_guessed_format()) {
                if let Ok(img) = img.decode()
                    && !stop.load(Ordering::Relaxed)
                {
                    show(to_pixels(&fit(&img.to_rgba8())));
                }
            }
        });
        PreviewPlayer { cancel }
    }
}

impl Drop for PreviewPlayer {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

fn play_gif(path: &Path, stop: &AtomicBool, show: &dyn Fn(Pixels)) {
    let mut cache: Vec<(Pixels, Duration)> = Vec::new();
    let mut cache_bytes = 0usize;
    let mut cacheable = true;
    loop {
        let Some(frames) = gif_frames(path) else { return };
        let mut shown = 0;
        for frame in frames {
            let Ok(frame) = frame else { break };
            if stop.load(Ordering::Relaxed) {
                return;
            }
            let started = Instant::now();
            let (num, den) = frame.delay().numer_denom_ms();
            // Browsers treat delays under 20 ms as 100 ms; do the same so such GIFs don't race.
            let mut delay = Duration::from_millis(if den == 0 { 100 } else { (num / den) as u64 });
            if delay < Duration::from_millis(20) {
                delay = Duration::from_millis(100);
            }
            let pixels = to_pixels(&fit(frame.buffer()));
            if cacheable {
                cache_bytes += pixels.as_bytes().len();
                if cache_bytes > FRAME_CACHE_BYTES {
                    cacheable = false;
                    cache = Vec::new();
                } else {
                    cache.push((pixels.clone(), delay));
                }
            }
            show(pixels);
            shown += 1;
            std::thread::sleep(delay.saturating_sub(started.elapsed()));
        }
        if shown <= 1 {
            return; // a still GIF
        }
        if cacheable {
            // Everything fits in memory: replay without decoding again.
            loop {
                for (pixels, delay) in &cache {
                    if stop.load(Ordering::Relaxed) {
                        return;
                    }
                    show(pixels.clone());
                    std::thread::sleep(*delay);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cpu_seconds() -> f64 {
        let stat = std::fs::read_to_string("/proc/self/stat").unwrap();
        let fields: Vec<&str> = stat.rsplit(')').next().unwrap().split_whitespace().collect();
        (fields[11].parse::<f64>().unwrap() + fields[12].parse::<f64>().unwrap()) / 100.0
    }

    /// Plays a real preview GIF for a few seconds and reports the CPU it costs (run with --ignored).
    #[test]
    #[ignore]
    fn gif_preview_cpu() {
        let path = std::env::var("GIF").expect("GIF=path");
        let frames = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let f = frames.clone();
        let before = cpu_seconds();
        let player = PreviewPlayer::start(PathBuf::from(path), move |_| {
            f.fetch_add(1, Ordering::Relaxed);
        });
        std::thread::sleep(Duration::from_secs(4));
        let first = cpu_seconds() - before;
        std::thread::sleep(Duration::from_secs(4));
        let second = cpu_seconds() - before - first;
        drop(player);
        println!("frames shown: {}, cpu first 4 s: {first:.2}s, next 4 s: {second:.2}s", frames.load(Ordering::Relaxed));
    }
}
