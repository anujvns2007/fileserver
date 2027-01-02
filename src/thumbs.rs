//! Image thumbnails for list/search/reels cards.
//!
//! Generated on demand from the stored original (image crate: jpeg/png/webp/
//! gif/bmp/tiff, EXIF orientation applied) and cached under `<dest>/.thumbs/`
//! as `<hash>_<w>.jpg`. Cache entries are dropped when the file is deleted;
//! anything left behind is swept at startup.

use std::path::{Path, PathBuf};

pub const MAX_W: u32 = 512;

/// Clamp a client-requested width to a supported thumbnail size.
pub fn width_of(requested: Option<u32>) -> u32 {
    match requested.unwrap_or(320) {
        0..=160 => 160,
        161..=320 => 320,
        _ => MAX_W,
    }
}

/// Decode `path`, apply EXIF orientation, scale to `w` wide (keeping aspect),
/// and encode as JPEG. Long side is capped to `w` so tall images shrink too.
/// Videos (mp4/mov/m4v/webm/mkv) get a representative frame instead of pixels.
pub fn render_jpeg(path: &Path, w: u32) -> Result<Vec<u8>, String> {
    if crate::media::is_video_ext(&path.to_string_lossy()) {
        return render_video_jpeg(path, w);
    }
    // Shared decoder: image crate formats + HEIC/HEIF via macOS ImageIO.
    let (rgba, orientation) = crate::media::decode_image(path)?;
    let mut img = image::DynamicImage::ImageRgba8(rgba);
    img.apply_orientation(orientation);
    let img = img.resize(w, w, image::imageops::FilterType::Triangle);
    let mut out = Vec::new();
    let mut enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 80);
    enc.encode_image(&img).map_err(|e| e.to_string())?;
    Ok(out)
}

/// Video thumbnail: extract a representative frame (EXIF-free, oriented by the
/// track transform) scaled to `w` and JPEG-encode it.
pub fn render_video_jpeg(path: &Path, w: u32) -> Result<Vec<u8>, String> {
    let dur = crate::media::video_duration(path);
    // Extract at a higher resolution than the target for a crisp downscale.
    let src_w = (w * 2).max(320);
    let rgba = crate::media::video_frame(path, crate::media::frame_time(dur), src_w)?;
    let img =
        image::DynamicImage::ImageRgba8(rgba).resize(w, w, image::imageops::FilterType::Triangle);
    let mut out = Vec::new();
    let mut enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 80);
    enc.encode_image(&img).map_err(|e| e.to_string())?;
    Ok(out)
}

/// Cached thumbnail for file `hash` at width `w`; renders + writes on miss.
/// `original` is the live file path. Returns `(path, freshly_rendered)`.
pub fn cached(dest: &Path, hash: &str, w: u32, original: &Path) -> Result<(PathBuf, bool), String> {
    let dir = dest.join(".thumbs");
    let key: String = hash
        .chars()
        .take(64)
        .filter(|c| c.is_ascii_alphanumeric())
        .collect();
    if key.is_empty() {
        return Err("bad hash".into());
    }
    let path = dir.join(format!("{}_{}.jpg", key, w));
    if path.exists() {
        return Ok((path, false));
    }
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let jpeg = render_jpeg(original, w)?;
    let tmp = dir.join(format!(".tmp-{}-{}-{}", key, w, std::process::id()));
    std::fs::write(&tmp, &jpeg).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, &path).map_err(|e| e.to_string())?;
    Ok((path, true))
}

/// Remove every cached size of one file's thumbnails (after delete/purge).
pub fn remove_for_hash(dest: &Path, hash: &str) -> usize {
    let key: String = hash
        .chars()
        .take(64)
        .filter(|c| c.is_ascii_alphanumeric())
        .collect();
    if key.is_empty() {
        return 0;
    }
    let mut n = 0;
    if let Ok(rd) = std::fs::read_dir(dest.join(".thumbs")) {
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            if name.starts_with(&format!("{key}_")) && std::fs::remove_file(e.path()).is_ok() {
                n += 1;
            }
        }
    }
    n
}

/// Drop cached thumbnails whose hash is not in `live` (e.g. deleted while the
/// server was down, or an old hash from a file replaced in place).
pub fn sweep_orphans(dest: &Path, live: &std::collections::HashSet<String>) -> usize {
    let mut n = 0;
    if let Ok(rd) = std::fs::read_dir(dest.join(".thumbs")) {
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            let key = name.split('_').next().unwrap_or("");
            let is_tmp = name.starts_with(".tmp-");
            let keep = !is_tmp && live.iter().any(|h| h.starts_with(key) && !key.is_empty());
            if !keep && std::fs::remove_file(e.path()).is_ok() {
                n += 1;
            }
        }
    }
    n
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn sample_png(w: u32, h: u32) -> Vec<u8> {
        let mut img = image::RgbImage::new(w, h);
        for (x, y, p) in img.enumerate_pixels_mut() {
            *p = image::Rgb([(x % 256) as u8, (y % 256) as u8, 128]);
        }
        let mut out = Vec::new();
        image::DynamicImage::ImageRgb8(img)
            .write_to(&mut Cursor::new(&mut out), image::ImageFormat::Png)
            .unwrap();
        out
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn video_frame_thumbnail_renders_jpeg() {
        let p =
            std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/tiny.mp4");
        if !p.exists() {
            return;
        }
        let jpg = render_jpeg(&p, 160).expect("video thumbnail");
        assert!(jpg.starts_with(&[0xFF, 0xD8]), "not a JPEG");
        let img = image::load_from_memory(&jpg).expect("decode jpeg");
        assert!(img.width() <= 160 && img.height() <= 160);
        assert!(img.width() > 0 && img.height() > 0);
    }

    #[test]
    fn width_clamps_to_supported_sizes() {
        assert_eq!(width_of(None), 320);
        assert_eq!(width_of(Some(1)), 160);
        assert_eq!(width_of(Some(160)), 160);
        assert_eq!(width_of(Some(200)), 320);
        assert_eq!(width_of(Some(320)), 320);
        assert_eq!(width_of(Some(9999)), 512);
    }

    #[test]
    fn renders_and_caches_a_jpeg_thumbnail() {
        let d = tempfile::tempdir().unwrap();
        let src = d.path().join("big.png");
        std::fs::write(&src, sample_png(1200, 800)).unwrap();
        let (p, fresh) = cached(d.path(), "abc123def456", 320, &src).unwrap();
        assert!(fresh);
        assert!(p.exists());
        let img = image::open(&p).unwrap();
        assert_eq!(img.width(), 320);
        assert_eq!(img.height(), 213); // 800/1200*320 rounded
                                       // Second call hits the cache (no re-render).
        let (p2, fresh2) = cached(d.path(), "abc123def456", 320, &src).unwrap();
        assert_eq!(p, p2);
        assert!(!fresh2);
        // A different width gets its own entry.
        let (p3, fresh3) = cached(d.path(), "abc123def456", 160, &src).unwrap();
        assert!(fresh3);
        assert_ne!(p, p3);
    }

    #[test]
    fn remove_and_sweep_drop_orphaned_thumbnails() {
        let d = tempfile::tempdir().unwrap();
        let src = d.path().join("a.png");
        std::fs::write(&src, sample_png(64, 64)).unwrap();
        cached(d.path(), "hashAAA", 160, &src).unwrap();
        cached(d.path(), "hashAAA", 320, &src).unwrap();
        cached(d.path(), "hashBBB", 160, &src).unwrap();
        assert_eq!(remove_for_hash(d.path(), "hashAAA"), 2);
        assert!(d.path().join(".thumbs/hashBBB_160.jpg").exists());
        // Sweep keeps only live hashes.
        let live: std::collections::HashSet<String> = ["hashBBB".to_string()].into_iter().collect();
        assert_eq!(sweep_orphans(d.path(), &live), 0);
        let live_empty = std::collections::HashSet::new();
        assert_eq!(sweep_orphans(d.path(), &live_empty), 1);
        assert!(!d.path().join(".thumbs/hashBBB_160.jpg").exists());
    }

    #[test]
    fn unreadable_image_is_an_error_not_a_panic() {
        let d = tempfile::tempdir().unwrap();
        let src = d.path().join("bad.jpg");
        std::fs::write(&src, b"not an image").unwrap();
        assert!(render_jpeg(&src, 160).is_err());
    }

    #[test]
    fn missing_source_is_an_error() {
        assert!(render_jpeg(Path::new("/nonexistent/nope.png"), 160).is_err());
    }
}
