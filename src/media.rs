//! Files shown on the LCD: still images, animated GIF/WebP and videos.
//! Animations are pre-encoded once so playback costs almost nothing.

use std::fs::File;
use std::io::BufReader;
use std::path::Path;
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::Duration;

use image::codecs::gif::GifDecoder;
use image::codecs::webp::WebPDecoder;
use image::imageops::FilterType;
use image::{AnimationDecoder, DynamicImage, Frames};
use tiny_skia::Pixmap;

use crate::{render, video};

/// Frame rate cap. The panel refreshes at 60 Hz and USB carries ~110 fps of
/// typical frames (`bench`), so 60 fps is the useful maximum; faster frames are merged.
pub const MAX_FPS: u32 = 60;
const MIN_FRAME: Duration = Duration::from_millis(1000 / MAX_FPS as u64);
/// Browsers treat GIF delays of 0-10 ms as "unspecified"; this is their usual substitute.
const DEFAULT_DELAY: Duration = Duration::from_millis(100);
/// Longer videos are cut to bound gallery size (about 3 MB per second at 60 fps).
const MAX_VIDEO: Duration = Duration::from_secs(60);

pub struct Frame {
    /// Rotated JPEG as sent to the device.
    pub wire: Vec<u8>,
    pub delay: Duration,
}

pub struct Animation {
    pub frames: Vec<Frame>,
    /// Unrotated first frame, for the preview.
    pub poster: Pixmap,
    /// The source was longer than what was kept.
    pub truncated: bool,
}

pub enum Media {
    Still(Pixmap),
    Animated(Animation),
}

/// Loads any supported file. Slow for videos; call off the streaming thread.
pub fn load(path: &Path, extra_rotation: f32) -> Result<Media, String> {
    load_with_progress(path, extra_rotation, |_| {})
}

/// Like `load`, reporting video decoding progress as 0.0..=1.0.
pub fn load_with_progress(path: &Path, extra_rotation: f32, progress: impl FnMut(f32)) -> Result<Media, String> {
    if video::is_video(path) {
        let mut builder = Builder::new(extra_rotation);
        let truncated = video::decode(path, MIN_FRAME, MAX_VIDEO, |img, delay| builder.push(img, delay), progress)?;
        return builder
            .finish(truncated)
            .map(Media::Animated)
            .ok_or_else(|| format!("{}: no video frames", path.display()));
    }
    if let Some(anim) = load_animation(path, extra_rotation)? {
        return Ok(Media::Animated(anim));
    }
    render::load_image(path).map(Media::Still).map_err(|e| format!("{}: {e}", path.display()))
}

/// Accumulates frames, merging runs of very short ones. Scaling and JPEG encoding
/// run on a pool of threads; that dominates load time for videos.
struct Builder {
    delays: Vec<Duration>,
    jobs: Option<mpsc::SyncSender<(usize, DynamicImage)>>,
    results: mpsc::Receiver<(usize, Vec<u8>, Option<Pixmap>)>,
    workers: Vec<thread::JoinHandle<()>>,
}

impl Builder {
    fn new(extra_rotation: f32) -> Builder {
        let threads = thread::available_parallelism().map_or(4, |n| n.get()).clamp(1, 8);
        // Bounded so a fast decoder cannot queue up hundreds of full-size frames.
        let (jobs, job_rx) = mpsc::sync_channel::<(usize, DynamicImage)>(threads);
        let job_rx = Arc::new(Mutex::new(job_rx));
        let (result_tx, results) = mpsc::channel();
        let workers = (0..threads)
            .map(|_| {
                let job_rx = job_rx.clone();
                let result_tx = result_tx.clone();
                thread::spawn(move || {
                    loop {
                        let job = job_rx.lock().expect("job queue").recv();
                        let Ok((index, img)) = job else { break };
                        // Triangle is much faster than Lanczos and fine for motion.
                        let canvas = render::fit_to_canvas(img, FilterType::Triangle);
                        let wire = render::to_jpeg(&render::rotate(&canvas, extra_rotation));
                        // Sample frame 0 plus sparse keyframes so fade-in-from-black videos get a visible thumbnail.
                        let poster = (index == 0 || (index <= 120 && index % 15 == 0)).then_some(canvas);
                        if result_tx.send((index, wire, poster)).is_err() {
                            break;
                        }
                    }
                })
            })
            .collect();
        Builder { delays: Vec::new(), jobs: Some(jobs), results, workers }
    }

    fn push(&mut self, img: DynamicImage, delay: Duration) {
        // Runs of very short frames would exceed the device's frame rate: drop the
        // later ones but keep their time, so the loop length stays the same.
        if delay < MIN_FRAME
            && let Some(last) = self.delays.last_mut().filter(|d| **d < MIN_FRAME)
        {
            *last += delay;
            return;
        }
        let index = self.delays.len();
        self.delays.push(delay);
        if let Some(jobs) = &self.jobs {
            let _ = jobs.send((index, img));
        }
    }

    /// `None` unless there are at least two frames.
    fn finish(mut self, truncated: bool) -> Option<Animation> {
        drop(self.jobs.take());
        for w in self.workers.drain(..) {
            let _ = w.join();
        }
        let mut wires: Vec<Option<Vec<u8>>> = vec![None; self.delays.len()];
        let mut poster: Option<(usize, u32, Pixmap)> = None;
        for (index, wire, p) in self.results.try_iter() {
            wires[index] = Some(wire);
            if let Some(cand) = p {
                let luma = mean_luma(&cand);
                let replace = match &poster {
                    None => true,
                    // Prefer the first clearly visible frame (luma >= 18), or brighter if all are dark.
                    Some((best_i, best_l, _)) => {
                        if *best_l < 18 && luma >= 18 {
                            true
                        } else if *best_l >= 18 && luma >= 18 {
                            index < *best_i
                        } else {
                            luma > *best_l
                        }
                    }
                };
                if replace {
                    poster = Some((index, luma, cand));
                }
            }
        }
        let poster = poster.map(|(_, _, p)| p);
        let frames: Vec<Frame> = wires
            .into_iter()
            .zip(&self.delays)
            .map(|(wire, &delay)| Frame { wire: wire.expect("every frame encoded"), delay })
            .collect();
        match (frames.len(), poster) {
            (n, Some(poster)) if n > 1 => Some(Animation { frames, poster, truncated }),
            _ => None,
        }
    }
}

/// Average brightness (0..=255) sampled on a sparse grid to detect black fade-in frames cheaply.
fn mean_luma(pixmap: &Pixmap) -> u32 {
    let pixels = pixmap.pixels();
    let mut sum = 0u64;
    let mut count = 0u64;
    for p in pixels.iter().step_by(64) {
        sum += (p.red() as u64 * 299 + p.green() as u64 * 587 + p.blue() as u64 * 114) / 1000;
        count += 1;
    }
    (sum / count.max(1)) as u32
}

/// Decodes an animated GIF/WebP. Returns `Ok(None)` for files that are not animated.
pub fn load_animation(path: &Path, extra_rotation: f32) -> Result<Option<Animation>, String> {
    let err = |e: image::ImageError| format!("{}: {e}", path.display());
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    let open = || File::open(path).map(BufReader::new).map_err(|e| format!("{}: {e}", path.display()));
    let frames: Frames = match ext.as_str() {
        "gif" => GifDecoder::new(open()?).map_err(err)?.into_frames(),
        "webp" => {
            let decoder = WebPDecoder::new(open()?).map_err(err)?;
            if !decoder.has_animation() {
                return Ok(None);
            }
            decoder.into_frames()
        }
        _ => return Ok(None),
    };

    let mut builder = Builder::new(extra_rotation);
    for frame in frames {
        let frame = frame.map_err(err)?;
        let (num, den) = frame.delay().numer_denom_ms();
        let delay = match Duration::from_micros(num as u64 * 1000 / den.max(1) as u64) {
            d if d <= Duration::from_millis(10) => DEFAULT_DELAY,
            d => d,
        };
        builder.push(DynamicImage::ImageRgba8(frame.into_buffer()), delay);
    }
    Ok(builder.finish(false))
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::codecs::gif::GifEncoder;
    use image::{Delay, Rgba, RgbaImage};

    fn write_gif(path: &Path, delays_ms: &[u32]) {
        let mut enc = GifEncoder::new(File::create(path).unwrap());
        for (i, &ms) in delays_ms.iter().enumerate() {
            let img = RgbaImage::from_pixel(64, 64, Rgba([(i * 60) as u8, 0, 0, 255]));
            let frame = image::Frame::from_parts(img, 0, 0, Delay::from_numer_denom_ms(ms, 1));
            enc.encode_frame(frame).unwrap();
        }
    }

    #[test]
    fn gif_unspecified_delay_uses_default() {
        let path = std::env::temp_dir().join("atmos-lcd-test.gif");
        write_gif(&path, &[100, 20, 0]);
        let anim = load_animation(&path, 0.0).unwrap().expect("animated");
        let delays: Vec<u128> = anim.frames.iter().map(|f| f.delay.as_millis()).collect();
        assert_eq!(delays, [100, 20, 100]);
        assert_eq!(&anim.frames[0].wire[..2], &[0xFF, 0xD8]);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn runs_of_short_frames_are_merged() {
        let ms = Duration::from_millis;
        let mut builder = Builder::new(0.0);
        // Two 8 ms frames exceed 60 fps and merge; the following normal frame stays.
        for delay in [100, 100, 8, 8, 100] {
            builder.push(DynamicImage::new_rgba8(64, 64), ms(delay));
        }
        let anim = builder.finish(false).expect("animated");
        let delays: Vec<Duration> = anim.frames.iter().map(|f| f.delay).collect();
        assert_eq!(delays, [ms(100), ms(100), ms(16), ms(100)]);
    }

    #[test]
    fn single_frame_gif_is_not_an_animation() {
        let path = std::env::temp_dir().join("atmos-lcd-still.gif");
        write_gif(&path, &[100]);
        assert!(load_animation(&path, 0.0).unwrap().is_none());
        let _ = std::fs::remove_file(path);
    }
}
