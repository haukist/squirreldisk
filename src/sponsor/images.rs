//! Sponsor pictures: PNG, JPEG and GIF, animated or not.
//!
//! Only local development catalogs (`SQUIRRELDISK_ADS`) are supported; remote
//! fetching and HTTP disk caching are disabled in this fork.

use std::collections::HashMap;
use std::io::Cursor;
use std::path::{Component, Path};
use std::sync::{Arc, Mutex};

/// Larger files are not decoded.
pub const MAX_BYTES: u64 = 4 << 20;
/// Larger pictures are not decoded.
const MAX_SIDE: u32 = 4096;
/// Frames are scaled down to fit this box: about twice the banner's size.
const FIT: (u32, u32) = (1000, 400);
/// An animation is cut here…
const MAX_FRAMES: usize = 300;
/// …or when its frames would take more memory than this.
const MAX_DECODED: usize = 64 << 20;

/// One frame: RGBA pixels and how long it shows.
pub struct Frame {
    pub rgba: Vec<u8>,
    pub delay_ms: u32,
}

/// A decoded picture; every frame has the same size.
pub struct Picture {
    pub size: [usize; 2],
    pub frames: Vec<Frame>,
}

/// Where a picture is.
pub enum State {
    Loading,
    Ready(Arc<Picture>),
    /// Not read or not decoded: the ad shows its texts.
    Failed,
}

/// Pictures by URL, filled in the background.
pub type Store = Arc<Mutex<HashMap<String, State>>>;

/// Checks that a relative local picture path (from `SQUIRRELDISK_ADS`) cannot
/// escape the catalog directory.
fn safe_local_rel(rel: &str) -> bool {
    let p = Path::new(rel);
    !rel.is_empty() && !p.is_absolute() && !p.components().any(|c| matches!(c, Component::ParentDir | Component::RootDir | Component::Prefix(_)))
}

/// Starts loading local development pictures (from `SQUIRRELDISK_ADS`) in the
/// background, rejecting absolute paths or `..` traversal.
pub fn request_local<'a>(store: &Store, urls: impl Iterator<Item = &'a str>, dir: &Path) {
    for url in urls {
        {
            let mut s = store.lock().unwrap();
            if s.contains_key(url) {
                continue;
            }
            s.insert(url.to_string(), State::Loading);
        }
        let (store, url, dir) = (store.clone(), url.to_string(), dir.to_path_buf());
        std::thread::spawn(move || {
            let bytes = safe_local_rel(&url).then(|| std::fs::read(dir.join(&url)).ok()).flatten();
            let state = match bytes.as_deref().and_then(decode) {
                Some(p) => State::Ready(Arc::new(p)),
                None => State::Failed,
            };
            store.lock().unwrap().insert(url, state);
        });
    }
}

fn limits() -> image::Limits {
    let mut l = image::Limits::default();
    l.max_image_width = Some(MAX_SIDE);
    l.max_image_height = Some(MAX_SIDE);
    l.max_alloc = Some(256 << 20);
    l
}

/// Scales `img` down to fit [`FIT`], keeping its proportions.
fn fit(img: image::RgbaImage) -> image::RgbaImage {
    let (w, h) = img.dimensions();
    let k = (FIT.0 as f32 / w as f32).min(FIT.1 as f32 / h as f32);
    if k >= 1.0 {
        return img;
    }
    let (nw, nh) = (((w as f32 * k).round() as u32).max(1), ((h as f32 * k).round() as u32).max(1));
    image::imageops::resize(&img, nw, nh, image::imageops::FilterType::Triangle)
}

/// Decodes a PNG, JPEG or GIF. None if it is something else, broken or too large.
pub fn decode(bytes: &[u8]) -> Option<Picture> {
    if bytes.len() as u64 > MAX_BYTES {
        return None;
    }
    let format = image::guess_format(bytes).ok()?;
    let mut frames = Vec::new();
    match format {
        image::ImageFormat::Gif => {
            use image::AnimationDecoder;
            let mut dec = image::codecs::gif::GifDecoder::new(Cursor::new(bytes)).ok()?;
            image::ImageDecoder::set_limits(&mut dec, limits()).ok()?;
            let mut used = 0;
            for f in dec.into_frames().take(MAX_FRAMES) {
                let Ok(f) = f else { break };
                let (n, d) = f.delay().numer_denom_ms();
                let ms = if d == 0 { 0 } else { n / d };
                // as browsers do: a delay this short means "default", 0.1 s
                let delay_ms = if ms < 20 { 100 } else { ms };
                let img = fit(f.into_buffer());
                used += img.len();
                if used > MAX_DECODED && !frames.is_empty() {
                    break;
                }
                frames.push((img, delay_ms));
            }
        }
        image::ImageFormat::Png | image::ImageFormat::Jpeg => {
            let mut r = image::ImageReader::with_format(Cursor::new(bytes), format);
            r.limits(limits());
            frames.push((fit(r.decode().ok()?.to_rgba8()), 0));
        }
        _ => return None,
    }
    let (w, h) = frames.first()?.0.dimensions();
    // every frame of a GIF has the canvas size; keep only those that match
    frames.retain(|(f, _)| f.dimensions() == (w, h));
    Some(Picture {
        size: [w as usize, h as usize],
        frames: frames.into_iter().map(|(f, delay_ms)| Frame { rgba: f.into_raw(), delay_ms }).collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png(w: u32, h: u32) -> Vec<u8> {
        let mut out = Vec::new();
        image::RgbaImage::from_pixel(w, h, image::Rgba([10, 20, 30, 255])).write_to(&mut Cursor::new(&mut out), image::ImageFormat::Png).unwrap();
        out
    }

    fn gif(frames: usize, delay_cs: u16) -> Vec<u8> {
        let mut out = Vec::new();
        {
            let mut enc = image::codecs::gif::GifEncoder::new(&mut out);
            for i in 0..frames {
                let img = image::RgbaImage::from_pixel(40, 10, image::Rgba([i as u8 * 40, 0, 0, 255]));
                let delay = image::Delay::from_numer_denom_ms(delay_cs as u32 * 10, 1);
                enc.encode_frame(image::Frame::from_parts(img, 0, 0, delay)).unwrap();
            }
        }
        out
    }

    #[test]
    fn still_pictures_scale_down() {
        let p = decode(&png(2000, 200)).unwrap();
        assert_eq!(p.size, [1000, 100]);
        assert_eq!(p.frames.len(), 1);
        assert_eq!(p.frames[0].rgba.len(), 1000 * 100 * 4);
        let small = decode(&png(300, 40)).unwrap();
        assert_eq!(small.size, [300, 40]);
    }

    #[test]
    fn animations_keep_their_timing() {
        let p = decode(&gif(3, 5)).unwrap();
        assert_eq!(p.frames.len(), 3);
        assert!(p.frames.iter().all(|f| f.delay_ms == 50));
        // 0 or 1 hundredths: the browsers' default
        assert!(decode(&gif(2, 1)).unwrap().frames.iter().all(|f| f.delay_ms == 100));
    }

    /// `SD_TEST_PICTURE=<file> cargo test -- --ignored decodes_a_file`
    #[test]
    #[ignore]
    fn decodes_a_file() {
        let bytes = std::fs::read(std::env::var("SD_TEST_PICTURE").unwrap()).unwrap();
        let p = decode(&bytes).expect("not decoded");
        eprintln!("{:?}, {} frames", p.size, p.frames.len());
    }

    #[test]
    fn safe_local_rel_rejects_traversal() {
        assert!(safe_local_rel("banner.png"));
        assert!(safe_local_rel("sub/banner.png"));
        assert!(!safe_local_rel("../secret.png"));
        assert!(!safe_local_rel("/etc/passwd"));
        assert!(!safe_local_rel(""));
    }

    #[test]
    fn rejects_junk() {
        assert!(decode(b"not a picture").is_none());
        assert!(decode(&[]).is_none());
        let mut big = png(10, 10);
        big.resize(MAX_BYTES as usize + 1, 0);
        assert!(decode(&big).is_none());
        // a header claiming a huge size
        assert!(decode(&png(5000, 2)).is_none());
    }
}
