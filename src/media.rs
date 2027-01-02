//! Media metadata & decoding helpers shared by the indexer, thumbnails, faces and
//! reels:
//! - EXIF `DateTimeOriginal` (JPEG/TIFF/HEIC) -> `taken_at` (UTC "YYYY-MM-DD HH:MM:SS")
//! - video duration (MP4/MOV/m4v `moov/mvhd`; WebM/MKV EBML `Duration`)
//! - HEIC/HEIF decoding via macOS ImageIO (`CGImageSource`) to an RGBA image
//!   (on other platforms HEIC stays undecodable).

use std::path::Path;

use image::{DynamicImage, ImageDecoder, RgbaImage};

/// Metadata probed from a file at record/index time.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct MediaMeta {
    /// EXIF DateTimeOriginal formatted as UTC "YYYY-MM-DD HH:MM:SS".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub taken_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_sec: Option<f32>,
}

impl MediaMeta {
    pub fn is_empty(&self) -> bool {
        self.taken_at.is_none() && self.duration_sec.is_none()
    }
}

pub fn is_heic_ext(name: &str) -> bool {
    let e = name.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    matches!(e.as_str(), "heic" | "heif")
}

/// Image file by extension (including HEIC/HEIF), regardless of the stored MIME —
/// some clients upload HEIC as application/octet-stream.
pub fn is_image_ext_name(name: &str) -> bool {
    let e = name.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    matches!(
        e.as_str(),
        "jpg" | "jpeg" | "png" | "webp" | "gif" | "bmp" | "tif" | "tiff" | "heic" | "heif"
    )
}

/// Photo or video (anything media.rs probes for metadata).
pub fn is_media_name(name: &str) -> bool {
    let e = name.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    matches!(
        e.as_str(),
        "jpg"
            | "jpeg"
            | "png"
            | "webp"
            | "gif"
            | "bmp"
            | "tif"
            | "tiff"
            | "heic"
            | "heif"
            | "mp4"
            | "m4v"
            | "mov"
            | "webm"
            | "mkv"
    )
}

pub fn is_video_ext(name: &str) -> bool {
    let e = name.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    matches!(e.as_str(), "mp4" | "m4v" | "mov" | "webm" | "mkv")
}

/// Probe EXIF taken-at and video duration for a stored file (cheap header/tail reads).
pub fn probe(path: &Path, name: &str) -> MediaMeta {
    let mut meta = MediaMeta::default();
    if is_video_ext(name) {
        meta.duration_sec = video_duration(path);
    } else {
        meta.taken_at = extract_taken_at(path);
    }
    meta
}

// ---------------------------------------------------------------------------
// EXIF DateTimeOriginal
// ---------------------------------------------------------------------------

/// EXIF DateTimeOriginal (tag 0x9003 in the Exif sub-IFD, else IFD0 0x0132
/// DateTime) as UTC "YYYY-MM-DD HH:MM:SS". Handles JPEG (APP1), raw TIFF and
/// HEIC/HEIF (EXIF item: "Exif\0\0" followed by the TIFF block).
pub fn extract_taken_at(path: &Path) -> Option<String> {
    use std::io::Read;
    // read_to_end appends: start empty, cap the read, take the first 512 KiB.
    let mut head = Vec::new();
    std::fs::File::open(path)
        .ok()?
        .take(512 * 1024)
        .read_to_end(&mut head)
        .ok()?;
    taken_at_from_bytes(&head)
}

pub fn taken_at_from_bytes(bytes: &[u8]) -> Option<String> {
    let tiff = tiff_block(bytes)?;
    tiff_taken_at(tiff)
}

/// Locate the TIFF block: raw TIFF header, JPEG APP1 Exif segment, or the
/// HEIC "Exif\0\0" item (TIFF header within the following bytes).
fn tiff_block(bytes: &[u8]) -> Option<&[u8]> {
    if bytes.len() >= 8 && (&bytes[..2] == b"II" || &bytes[..2] == b"MM") {
        return Some(bytes);
    }
    if bytes.len() >= 4 && bytes[0] == 0xFF && bytes[1] == 0xD8 {
        let mut i = 2usize;
        while i + 4 <= bytes.len() {
            if bytes[i] != 0xFF {
                break;
            }
            let m = bytes[i + 1];
            if m == 0xD8 || (0xD0..=0xD7).contains(&m) {
                i += 2;
                continue;
            }
            if m == 0xD9 || m == 0xDA {
                break;
            }
            let len = ((bytes[i + 2] as usize) << 8) | bytes[i + 3] as usize;
            if len < 2 || i + 2 + len > bytes.len() {
                break;
            }
            if m == 0xE1 {
                let seg = &bytes[i + 4..i + 2 + len];
                if seg.starts_with(b"Exif\x00\x00") {
                    return Some(&seg[6..]);
                }
            }
            i += 2 + len;
        }
        return None;
    }
    // HEIC/HEIF: the Exif item carries "Exif\0\0" then the TIFF block (a 4-byte
    // offset may precede it). Scan a bounded window for the TIFF signature.
    let marker = b"Exif\x00\x00";
    let mut from = 0usize;
    while let Some(pos) = find(&bytes[from..], marker) {
        let at = from + pos + marker.len();
        let end = bytes.len().min(at + 4096);
        let window = &bytes[at..end];
        if let Some(p) = find(window, b"II*\x00").or_else(|| find(window, b"MM\x00*")) {
            return Some(&window[p..]);
        }
        from = at;
    }
    None
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || hay.len() < needle.len() {
        return None;
    }
    hay.windows(needle.len()).position(|w| w == needle)
}

/// IFD0 DateTime (0x0132) or Exif DateTimeOriginal (0x9003). Formats
/// "YYYY:MM:DD HH:MM:SS" (optionally with a subsecond/timezone suffix) into
/// "YYYY-MM-DD HH:MM:SS".
fn tiff_taken_at(t: &[u8]) -> Option<String> {
    if t.len() < 8 {
        return None;
    }
    let le = match (t[0], t[1]) {
        (b'I', b'I') => true,
        (b'M', b'M') => false,
        _ => return None,
    };
    let u16_at = |o: usize| -> Option<u16> {
        let b = t.get(o..o.checked_add(2)?)?;
        Some(if le {
            u16::from_le_bytes([b[0], b[1]])
        } else {
            u16::from_be_bytes([b[0], b[1]])
        })
    };
    let u32_at = |o: usize| -> Option<u32> {
        let b = t.get(o..o.checked_add(4)?)?;
        Some(if le {
            u32::from_le_bytes([b[0], b[1], b[2], b[3]])
        } else {
            u32::from_be_bytes([b[0], b[1], b[2], b[3]])
        })
    };
    if u16_at(2)? != 42 {
        return None;
    }
    let ifd0 = u32_at(4)? as usize;
    let n0 = u16_at(ifd0)? as usize;
    let mut exif_ifd: Option<usize> = None;
    let mut date_ifd0: Option<String> = None;
    for i in 0..n0 {
        let e = ifd0.checked_add(2)?.checked_add(i.checked_mul(12)?)?;
        let tag = u16_at(e)?;
        match tag {
            0x8769 => exif_ifd = Some(u32_at(e + 8)? as usize),
            0x0132 => date_ifd0 = ascii_value(t, e, u16_at, u32_at),
            _ => {}
        }
    }
    let mut dates: Vec<String> = Vec::new();
    if let Some(ifd) = exif_ifd {
        let n = u16_at(ifd)? as usize;
        for i in 0..n {
            let e = ifd.checked_add(2)?.checked_add(i.checked_mul(12)?)?;
            let tag = u16_at(e)?;
            // 0x9003 DateTimeOriginal, 0x9004 DateTimeDigitized
            if tag == 0x9003 || tag == 0x9004 {
                if let Some(d) = ascii_value(t, e, u16_at, u32_at) {
                    dates.push(d);
                }
            }
        }
    }
    if let Some(d) = date_ifd0 {
        dates.push(d);
    }
    dates.iter().find_map(|d| normalize_exif_date(d))
}

fn ascii_value(
    t: &[u8],
    e: usize,
    u16_at: impl Fn(usize) -> Option<u16>,
    u32_at: impl Fn(usize) -> Option<u32>,
) -> Option<String> {
    let typ = u16_at(e + 2)?;
    let cnt = u32_at(e + 4)? as usize;
    if typ != 2 || cnt == 0 || cnt > 64 {
        return None;
    }
    let off = if cnt <= 4 {
        e + 8
    } else {
        u32_at(e + 8)? as usize
    };
    let raw = t.get(off..off.checked_add(cnt)?)?;
    let s = raw.split(|b| *b == 0).next().unwrap_or(raw);
    let s = String::from_utf8_lossy(s).trim().to_string();
    (!s.is_empty()).then_some(s)
}

/// "2026:12:23 11:14:51" (or with +HH:MM suffix / "2026-12-23 11:14:51") ->
/// "2026-12-23 11:14:51". Rejects the all-zero placeholder dates cameras write.
pub fn normalize_exif_date(raw: &str) -> Option<String> {
    let s = raw.trim();
    if s.len() < 19 {
        return None;
    }
    let s = if s.as_bytes()[4] == b':' {
        format!("{}-{}-{}", &s[0..4], &s[5..7], &s[8..10]) + &s[10..]
    } else {
        s.to_string()
    };
    let c: Vec<char> = s.chars().collect();
    if c.len() < 19 {
        return None;
    }
    let digits_ok = |a: usize, z: usize| c[a..z].iter().all(|x| x.is_ascii_digit());
    if !(digits_ok(0, 4)
        && digits_ok(5, 7)
        && digits_ok(8, 10)
        && digits_ok(11, 13)
        && digits_ok(14, 16)
        && digits_ok(17, 19))
    {
        return None;
    }
    if !(c[4] == '-'
        && c[7] == '-'
        && (c[10] == ' ' || c[10] == 'T')
        && c[13] == ':'
        && c[16] == ':')
    {
        return None;
    }
    let y: i32 = s[0..4].parse().ok()?;
    let mo: u32 = s[5..7].parse().ok()?;
    let d: u32 = s[8..10].parse().ok()?;
    let h: u32 = s[11..13].parse().ok()?;
    let mi: u32 = s[14..16].parse().ok()?;
    let se: u32 = s[17..19].parse().ok()?;
    if !(1900..=2200).contains(&y)
        || !(1..=12).contains(&mo)
        || !(1..=31).contains(&d)
        || h > 23
        || mi > 59
        || se > 60
    {
        return None;
    }
    Some(format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
        y,
        mo,
        d,
        h,
        mi,
        se.min(59)
    ))
}

// ---------------------------------------------------------------------------
// Video duration
// ---------------------------------------------------------------------------

/// Duration in seconds for MP4/MOV/M4V (`moov/mvhd` version 0/1) or WebM/MKV
/// (EBML Segment Info `Duration` / `TimecodeScale` scaled to float Seconds).
pub fn video_duration(path: &Path) -> Option<f32> {
    if let Some(d) = mp4_duration(path) {
        return Some(d);
    }
    ebml_duration(path)
}

/// Read `moov/mvhd` from an ISO-BMFF file. `moov` may sit at the end of a
/// non-faststart file, so the tail is scanned for the atom as a fallback.
fn mp4_duration(path: &Path) -> Option<f32> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = std::fs::File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    if len < 16 {
        return None;
    }
    // Scan top-level boxes from the head: ftyp, moov, mdat (skip mdat payload).
    let mut pos = 0u64;
    let head_len = len.min(64 * 1024 * 1024);
    let mut head = vec![0u8; head_len as usize];
    f.read_exact(&mut head).ok()?;
    while pos + 8 <= head_len {
        let size32 = u32::from_be_bytes(head[pos as usize..pos as usize + 4].try_into().ok()?);
        let typ = &head[pos as usize + 4..pos as usize + 8];
        let (size, hdr) = if size32 == 1 {
            if pos + 16 > head_len {
                break;
            }
            let s = u64::from_be_bytes(head[pos as usize + 8..pos as usize + 16].try_into().ok()?);
            (s, 16u64)
        } else if size32 == 0 {
            (head_len - pos, 8u64)
        } else {
            (size32 as u64, 8u64)
        };
        if size < hdr {
            break;
        }
        if typ == b"moov" {
            let start = (pos + hdr) as usize;
            let end = (pos + size).min(head_len) as usize;
            return mvhd_from_moov(&head[start..end]);
        }
        pos += size;
    }
    // Non-faststart: moov is after mdat, near the tail (scan last 8 MB for a moov
    // box header that parses as a valid mvhd).
    let tail_len = len.min(8 * 1024 * 1024);
    f.seek(SeekFrom::Start(len - tail_len)).ok()?;
    let mut tail = vec![0u8; tail_len as usize];
    f.read_exact(&mut tail).ok()?;
    let mut from = 0usize;
    while let Some(p) = find(&tail[from..], b"moov") {
        let at = from + p;
        if at >= 4 {
            let size = u32::from_be_bytes(tail[at - 4..at].try_into().ok()?) as usize;
            let body_start = at + 4;
            let body_end = (at - 4 + size).min(tail.len());
            if body_end > body_start {
                if let Some(d) = mvhd_from_moov(&tail[body_start..body_end]) {
                    return Some(d);
                }
            }
        }
        from = at + 4;
    }
    None
}

fn mvhd_from_moov(moov: &[u8]) -> Option<f32> {
    let mut pos = 0usize;
    while pos + 8 <= moov.len() {
        let size = u32::from_be_bytes(moov[pos..pos + 4].try_into().ok()?) as usize;
        let typ = &moov[pos + 4..pos + 8];
        if size < 8 || pos + size > moov.len() {
            break;
        }
        if typ == b"mvhd" {
            let v = moov[pos + 8];
            if v == 1 {
                if pos + 40 > moov.len() {
                    return None;
                }
                let timescale = u32::from_be_bytes(moov[pos + 28..pos + 32].try_into().ok()?);
                let duration = u64::from_be_bytes(moov[pos + 32..pos + 40].try_into().ok()?);
                if timescale == 0 || duration == 0 || duration == u64::MAX {
                    return None;
                }
                return Some((duration as f64 / timescale as f64) as f32);
            }
            if pos + 28 > moov.len() {
                return None;
            }
            let timescale = u32::from_be_bytes(moov[pos + 20..pos + 24].try_into().ok()?);
            let duration = u32::from_be_bytes(moov[pos + 24..pos + 28].try_into().ok()?);
            if timescale == 0 || duration == 0 || duration == u32::MAX {
                return None;
            }
            return Some((duration as f64 / timescale as f64) as f32);
        }
        pos += size;
    }
    None
}

/// Minimal EBML reader for WebM/MKV: nested master elements are walked by size;
/// float `Duration` (0x4489) is scaled by `TimecodeScale` (0x2AD7B1, default 1 ms).
fn ebml_duration(path: &Path) -> Option<f32> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = std::fs::File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    let head_len = len.min(4 * 1024 * 1024);
    let mut head = vec![0u8; head_len as usize];
    f.read_exact(&mut head).ok()?;
    let mut i = 0usize;
    // Skip EBML header element.
    let (id, id_len) = vint_id(&head[i..])?;
    i += id_len;
    let (sz, sz_len) = vint_size(&head[i..])?;
    i += sz_len;
    if id != 0x1A45DFA3 {
        return None;
    }
    i += sz as usize;
    if i >= head.len() {
        return None;
    }
    let (id, id_len) = vint_id(&head[i..])?;
    i += id_len;
    let (seg_size, sz_len) = vint_size(&head[i..])?;
    i += sz_len;
    if id != 0x18538067 {
        return None;
    }
    let _ = seg_size;
    // Walk Segment children: seek until Segment Info (0x1549A966).
    loop {
        if i + 4 >= head.len() {
            break;
        }
        let (id, id_len) = vint_id(&head[i..])?;
        i += id_len;
        let (sz, sz_len) = vint_size(&head[i..])?;
        i += sz_len;
        if id == 0x1549A966 {
            let end = head.len().min(i + sz as usize);
            return parse_segment_info(&head[i..end]);
        }
        if sz == u64::MAX {
            break;
        }
        i = i.checked_add(sz as usize)?;
    }
    // Segment Info may be near the end on a large file: scan the tail for its ID.
    let tail_len = len.min(2 * 1024 * 1024);
    f.seek(SeekFrom::Start(len - tail_len)).ok()?;
    let mut tail = vec![0u8; tail_len as usize];
    f.read_exact(&mut tail).ok()?;
    let sig = [0x15u8, 0x49, 0xA9, 0x66];
    if let Some(p) = find(&tail, &sig) {
        let mut j = p + 4;
        let (sz, sz_len) = vint_size(&tail[j..])?;
        j += sz_len;
        let end = tail.len().min(j + sz as usize);
        return parse_segment_info(&tail[j..end]);
    }
    None
}

fn parse_segment_info(info: &[u8]) -> Option<f32> {
    let mut i = 0usize;
    let mut scale = 1_000_000f64; // 1 ms default
    let mut duration: Option<f64> = None;
    while i + 2 < info.len() {
        let (id, id_len) = vint_id(&info[i..])?;
        i += id_len;
        let (sz, sz_len) = vint_size(&info[i..])?;
        i += sz_len;
        let end = info.len().min(i + sz as usize);
        let body = info.get(i..end)?;
        match id {
            0x2AD7B1 => {
                let mut v = 0u64;
                for b in body.iter().take(8) {
                    v = (v << 8) | *b as u64;
                }
                if v > 0 {
                    scale = v as f64;
                }
            }
            0x4489 => {
                if body.len() == 4 {
                    duration = Some(f32::from_be_bytes(body.try_into().ok()?) as f64);
                } else if body.len() == 8 {
                    duration = Some(f64::from_be_bytes(body.try_into().ok()?));
                }
            }
            _ => {}
        }
        i = end;
    }
    duration.map(|d| (d * scale / 1e9) as f32)
}

fn vint_id(b: &[u8]) -> Option<(u64, usize)> {
    let first = *b.first()?;
    if first == 0 {
        return None;
    }
    let len = first.leading_zeros() as usize + 1;
    if len > 4 || b.len() < len {
        return None;
    }
    let mut v = first as u64;
    for x in &b[1..len] {
        v = (v << 8) | *x as u64;
    }
    Some((v, len))
}

fn vint_size(b: &[u8]) -> Option<(u64, usize)> {
    let first = *b.first()?;
    if first == 0 {
        return None;
    }
    let len = first.leading_zeros() as usize + 1;
    if len > 8 || b.len() < len {
        return None;
    }
    let mut v = (first as u64) & ((1u64 << (8 - len)) - 1);
    let mut all_one = v == (1u64 << (8 - len)) - 1;
    for x in &b[1..len] {
        v = (v << 8) | *x as u64;
        if *x != 0xFF {
            all_one = false;
        }
    }
    Some((if all_one { u64::MAX } else { v }, len))
}

// ---------------------------------------------------------------------------
// Image decoding (HEIC via macOS ImageIO)
// ---------------------------------------------------------------------------

/// Decode any supported image to RGBA8 + EXIF orientation. Uses the `image`
/// crate for JPEG/PNG/WebP/GIF/BMP/TIFF and macOS ImageIO for HEIC/HEIF.
pub fn decode_image(path: &Path) -> Result<(RgbaImage, image::metadata::Orientation), String> {
    if is_heic_path(path) {
        return decode_heic(path);
    }
    let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
    decode_image_bytes(&bytes)
}

fn is_heic_path(path: &Path) -> bool {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if matches!(ext.as_str(), "heic" | "heif") {
        return true;
    }
    // Content sniff for mislabelled files: ftyp brand heic/heix/mif1/msf1/hevc.
    let mut head = [0u8; 16];
    use std::io::Read;
    if let Ok(mut f) = std::fs::File::open(path) {
        if f.read_exact(&mut head).is_ok() && &head[4..8] == b"ftyp" {
            return matches!(
                &head[8..12],
                b"heic" | b"heix" | b"hevc" | b"hevx" | b"mif1" | b"msf1"
            );
        }
    }
    false
}

pub fn decode_image_bytes(
    bytes: &[u8],
) -> Result<(RgbaImage, image::metadata::Orientation), String> {
    let reader = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|e| e.to_string())?;
    let mut decoder = reader.into_decoder().map_err(|e| e.to_string())?;
    let orientation = decoder
        .orientation()
        .unwrap_or(image::metadata::Orientation::NoTransforms);
    let img = DynamicImage::from_decoder(decoder).map_err(|e| e.to_string())?;
    Ok((img.to_rgba8(), orientation))
}

/// Decode HEIC/HEIF bytes with macOS ImageIO. Returns RGBA8 (not yet rotated) and
/// the EXIF orientation (parsed from the file's TIFF block). Not available off macOS.
#[cfg(target_os = "macos")]
pub fn decode_heic(path: &Path) -> Result<(RgbaImage, image::metadata::Orientation), String> {
    let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
    let (img, oriented) = decode_heic_bytes_macos(&bytes)?;
    // The ImageIO thumbnail path applies EXIF orientation already; only the
    // full-decode fallback needs the caller to rotate.
    let orientation = if oriented {
        image::metadata::Orientation::NoTransforms
    } else {
        tiff_block(&bytes)
            .and_then(tiff_orientation)
            .and_then(image::metadata::Orientation::from_exif)
            .unwrap_or(image::metadata::Orientation::NoTransforms)
    };
    Ok((img, orientation))
}

#[cfg(not(target_os = "macos"))]
pub fn decode_heic(_path: &Path) -> Result<(RgbaImage, image::metadata::Orientation), String> {
    Err("HEIC decoding is only available on macOS".into())
}

fn tiff_orientation(t: &[u8]) -> Option<u8> {
    if t.len() < 8 {
        return None;
    }
    let le = match (t[0], t[1]) {
        (b'I', b'I') => true,
        (b'M', b'M') => false,
        _ => return None,
    };
    let u16_at = |o: usize| -> Option<u16> {
        let b = t.get(o..o.checked_add(2)?)?;
        Some(if le {
            u16::from_le_bytes([b[0], b[1]])
        } else {
            u16::from_be_bytes([b[0], b[1]])
        })
    };
    let u32_at = |o: usize| -> Option<u32> {
        let b = t.get(o..o.checked_add(4)?)?;
        Some(if le {
            u32::from_le_bytes([b[0], b[1], b[2], b[3]])
        } else {
            u32::from_be_bytes([b[0], b[1], b[2], b[3]])
        })
    };
    if u16_at(2)? != 42 {
        return None;
    }
    let ifd0 = u32_at(4)? as usize;
    let n0 = u16_at(ifd0)? as usize;
    for i in 0..n0 {
        let e = ifd0.checked_add(2)?.checked_add(i.checked_mul(12)?)?;
        if u16_at(e)? == 0x0112 {
            return Some(u16_at(e + 8)? as u8);
        }
    }
    None
}

/// macOS ImageIO (CGImageSource) -> RGBA8 buffer. Plain FFI to ImageIO /
/// CoreGraphics / CoreFoundation (no extra crate dependency). Large sources are
/// decoded through `CGImageSourceCreateThumbnailAtIndex` (max 2048 px, EXIF
/// orientation applied); the orientation returned to the caller is then identity.
#[cfg(target_os = "macos")]
fn decode_heic_bytes_macos(bytes: &[u8]) -> Result<(RgbaImage, bool), String> {
    use std::ffi::{c_char, c_void, CString};

    #[link(name = "ImageIO", kind = "framework")]
    extern "C" {
        fn CGImageSourceCreateWithData(data: *const c_void, options: *const c_void) -> *mut c_void;
        fn CGImageSourceCreateImageAtIndex(
            source: *mut c_void,
            index: usize,
            options: *const c_void,
        ) -> *mut c_void;
        fn CGImageSourceCreateThumbnailAtIndex(
            source: *mut c_void,
            index: usize,
            options: *const c_void,
        ) -> *mut c_void;
    }
    #[link(name = "CoreGraphics", kind = "framework")]
    extern "C" {
        fn CGBitmapContextCreate(
            data: *mut c_void,
            width: usize,
            height: usize,
            bits_per_component: usize,
            bytes_per_row: usize,
            space: *const c_void,
            bitmap_info: u32,
        ) -> *mut c_void;
        fn CGBitmapContextGetData(context: *mut c_void) -> *mut c_void;
        fn CGContextDrawImage(context: *mut c_void, rect: CGRect, image: *const c_void);
        fn CGContextRelease(context: *mut c_void);
        fn CGImageGetWidth(image: *const c_void) -> usize;
        fn CGImageGetHeight(image: *const c_void) -> usize;
        fn CGImageRelease(image: *mut c_void);
        fn CGColorSpaceCreateDeviceRGB() -> *mut c_void;
        fn CGColorSpaceRelease(space: *mut c_void);
    }
    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        fn CFRelease(cf: *const c_void);
        fn CFDataCreate(alloc: *const c_void, bytes: *const u8, length: isize) -> *mut c_void;
        fn CFDictionaryCreateMutable(
            alloc: *const c_void,
            capacity: isize,
            key_callbacks: *const c_void,
            value_callbacks: *const c_void,
        ) -> *mut c_void;
        fn CFDictionarySetValue(dict: *mut c_void, key: *const c_void, value: *const c_void);
        fn CFStringCreateWithCString(
            alloc: *const c_void,
            s: *const c_char,
            encoding: u32,
        ) -> *mut c_void;
        fn CFNumberCreate(
            alloc: *const c_void,
            the_type: i32,
            value_ptr: *const c_void,
        ) -> *mut c_void;
        static kCFTypeDictionaryKeyCallBacks: u8;
        static kCFTypeDictionaryValueCallBacks: u8;
        static kCFBooleanTrue: *const c_void;
    }

    const MAX_SIDE: isize = 2048;
    const K_CF_STRING_ENCODING_UTF8: u32 = 0x08000100;
    const ALPHA_PREMULTIPLIED_LAST: u32 = 1;
    #[repr(C)]
    struct CGPoint {
        x: f64,
        y: f64,
    }
    #[repr(C)]
    struct CGSize {
        width: f64,
        height: f64,
    }
    #[repr(C)]
    struct CGRect {
        origin: CGPoint,
        size: CGSize,
    }

    unsafe {
        let cfdata = CFDataCreate(std::ptr::null(), bytes.as_ptr(), bytes.len() as isize);
        if cfdata.is_null() {
            return Err("ImageIO: CFData alloc failed".into());
        }
        let src = CGImageSourceCreateWithData(cfdata, std::ptr::null());
        CFRelease(cfdata);
        if src.is_null() {
            return Err("ImageIO: cannot open HEIC".into());
        }
        // Thumbnail options: decode from the image (not the embedded thumbnail),
        // cap longest side, and honour EXIF orientation.
        let mut cg: *mut c_void = std::ptr::null_mut();
        let mut oriented = false;
        let dict = CFDictionaryCreateMutable(
            std::ptr::null(),
            0,
            &kCFTypeDictionaryKeyCallBacks as *const u8 as *const c_void,
            &kCFTypeDictionaryValueCallBacks as *const u8 as *const c_void,
        );
        if !dict.is_null() {
            let key = |s: &str| -> *mut c_void {
                let c = CString::new(s).unwrap_or_default();
                CFStringCreateWithCString(std::ptr::null(), c.as_ptr(), K_CF_STRING_ENCODING_UTF8)
            };
            let k_always = key("kCGImageSourceCreateThumbnailFromImageAlways");
            let k_side = key("kCGImageSourceThumbnailMaxPixelSize");
            let k_xform = key("kCGImageSourceCreateThumbnailWithTransform");
            // kCFNumberSInt32Type = 3 (kCFNumberCFIndexType is an internal symbol);
            // max pixel size is a CFNumber (int).
            let side: i32 = MAX_SIDE as i32;
            let num = CFNumberCreate(std::ptr::null(), 3, &side as *const i32 as *const c_void);
            if !k_always.is_null() && !k_side.is_null() && !k_xform.is_null() && !num.is_null() {
                CFDictionarySetValue(dict, k_always, kCFBooleanTrue);
                CFDictionarySetValue(dict, k_side, num);
                CFDictionarySetValue(dict, k_xform, kCFBooleanTrue);
                cg = CGImageSourceCreateThumbnailAtIndex(src, 0, dict);
                oriented = !cg.is_null();
            }
            if !k_always.is_null() {
                CFRelease(k_always);
            }
            if !k_side.is_null() {
                CFRelease(k_side);
            }
            if !k_xform.is_null() {
                CFRelease(k_xform);
            }
            if !num.is_null() {
                CFRelease(num);
            }
            CFRelease(dict);
        }
        if cg.is_null() {
            cg = CGImageSourceCreateImageAtIndex(src, 0, std::ptr::null());
        }
        CFRelease(src);
        if cg.is_null() {
            return Err("ImageIO: cannot decode HEIC".into());
        }
        let out: Result<(RgbaImage, bool), String> = (|| {
            let w = CGImageGetWidth(cg);
            let h = CGImageGetHeight(cg);
            if w == 0 || h == 0 {
                return Err("ImageIO: empty image".into());
            }
            let space = CGColorSpaceCreateDeviceRGB();
            if space.is_null() {
                return Err("ImageIO: no colorspace".into());
            }
            let ctx = CGBitmapContextCreate(
                std::ptr::null_mut(),
                w,
                h,
                8,
                w * 4,
                space,
                ALPHA_PREMULTIPLIED_LAST,
            );
            CGColorSpaceRelease(space);
            if ctx.is_null() {
                return Err("ImageIO: no bitmap context".into());
            }
            let rect = CGRect {
                origin: CGPoint { x: 0.0, y: 0.0 },
                size: CGSize {
                    width: w as f64,
                    height: h as f64,
                },
            };
            CGContextDrawImage(ctx, rect, cg);
            let ptr = CGBitmapContextGetData(ctx) as *const u8;
            let res = if ptr.is_null() {
                Err("ImageIO: no pixel buffer".into())
            } else {
                let slice = std::slice::from_raw_parts(ptr, w * h * 4);
                // Un-premultiply so RGBA matches PNG conventions (alpha is opaque for photos).
                let mut buf = slice.to_vec();
                let opaque =
                    w * h > 0 && buf.as_chunks::<4>().0.iter().take(64).all(|p| p[3] == 255);
                if !opaque {
                    for px in buf.as_chunks_mut::<4>().0.iter_mut() {
                        let a = px[3] as u32;
                        if a > 0 && a < 255 {
                            for c in px.iter_mut().take(3) {
                                *c = ((*c as u32 * 255) / a).min(255) as u8;
                            }
                        }
                    }
                }
                RgbaImage::from_raw(w as u32, h as u32, buf)
                    .map(|img| (img, oriented))
                    .ok_or_else(|| "ImageIO: bad dimensions".to_string())
            };
            CGContextRelease(ctx);
            res
        })();
        CGImageRelease(cg);
        out
    }
}

// ---------------------------------------------------------------------------
// Video frame extraction (macOS AVFoundation; ffmpeg hook for other platforms)
// ---------------------------------------------------------------------------

/// Representative frame time for a video of `duration` seconds (10% in, at most
/// 1.5 s, at least 0.2 s) so the frame is not the black first frame.
pub fn frame_time(duration: Option<f32>) -> f64 {
    match duration {
        Some(d) if d.is_finite() && d > 0.0 => ((d as f64) * 0.1).clamp(0.2, 1.5),
        _ => 0.5,
    }
}

/// Extract one video frame as RGBA8 (long side capped at `max_side`), with
/// orientation from the track transform. On macOS AVFoundation is used; when
/// `ffmpeg` is installed it is tried first? No: AVFoundation first on macOS,
/// ffmpeg only when AVFoundation is unavailable (other platforms or failure).
pub fn video_frame(path: &Path, at_secs: f64, max_side: u32) -> Result<RgbaImage, String> {
    #[cfg(target_os = "macos")]
    {
        match video_frame_macos(path, at_secs, max_side) {
            Ok(img) => Ok(img),
            // AVFoundation unavailable (e.g. sandboxed): try ffmpeg when installed.
            Err(e) => video_frame_ffmpeg(path, at_secs, max_side)
                .map_err(|fe| format!("AVFoundation: {e}; ffmpeg: {fe}")),
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        video_frame_ffmpeg(path, at_secs, max_side)
    }
}

/// Extract a video frame with an external `ffmpeg` binary (any platform), scaled
/// to fit `max_side`, as PNG on stdout.
pub fn video_frame_ffmpeg(path: &Path, at_secs: f64, max_side: u32) -> Result<RgbaImage, String> {
    use std::process::{Command, Stdio};
    let mut cmd = Command::new("ffmpeg");
    cmd.args([
        "-v",
        "error",
        "-ss",
        &format!("{:.3}", at_secs.max(0.0)),
        "-i",
    ])
    .arg(path)
    .args([
        "-frames:v",
        "1",
        "-vf",
        &format!(
            "scale='min({m},iw)':'min({m},ih)':force_original_aspect_ratio=decrease",
            m = max_side
        ),
        "-f",
        "image2pipe",
        "-vcodec",
        "png",
        "-",
    ])
    .stdin(Stdio::null())
    .stderr(Stdio::piped())
    .stdout(Stdio::piped());
    let out = cmd.output().map_err(|e| format!("ffmpeg spawn: {e}"))?;
    if !out.status.success() || out.stdout.is_empty() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(format!("ffmpeg frame failed: {}", err.trim()));
    }
    let img = image::load_from_memory(&out.stdout).map_err(|e| format!("frame decode: {e}"))?;
    Ok(img.to_rgba8())
}

#[cfg(target_os = "macos")]
fn video_frame_macos(path: &Path, at_secs: f64, max_side: u32) -> Result<RgbaImage, String> {
    use objc2::rc::autoreleasepool;
    use objc2_av_foundation::{AVAssetImageGenerator, AVURLAsset};
    use objc2_core_foundation::CGSize;
    use objc2_core_media::CMTime;
    use objc2_foundation::{NSString, NSURL};

    let p = path.to_str().ok_or_else(|| "non-utf8 path".to_string())?;
    let size = max_side.max(16) as f64;
    autoreleasepool(|_| -> Result<RgbaImage, String> {
        unsafe {
            let ns_path = NSString::from_str(p);
            let url = NSURL::fileURLWithPath(&ns_path);
            let asset = AVURLAsset::URLAssetWithURL_options(&url, None);
            let gen = AVAssetImageGenerator::assetImageGeneratorWithAsset(&asset);
            gen.setAppliesPreferredTrackTransform(true);
            gen.setMaximumSize(CGSize {
                width: size,
                height: size,
            });
            // Seek a little past the start (some codecs have no frame at t=0 exactly).
            let dur = video_duration(path).unwrap_or(0.0) as f64;
            let mut t = at_secs.max(0.0);
            if dur > 0.0 && t > dur - 0.05 {
                t = (dur * 0.5).max(0.0);
            }
            let cm = CMTime::new((t * 600.0).round() as i64, 600);
            let cg = gen
                .copyCGImageAtTime_actualTime_error(cm, std::ptr::null_mut())
                .map_err(|e| format!("frame: {e}"))?;
            cgimage_to_rgba(&cg)
        }
    })
}

/// Copy a CGImage into RGBA8 (un-premultiplied).
#[cfg(target_os = "macos")]
pub(crate) fn cgimage_to_rgba(cg: &objc2_core_graphics::CGImage) -> Result<RgbaImage, String> {
    use objc2_core_foundation::CFRetained;
    use objc2_core_graphics::{CGBitmapInfo, CGColorSpace, CGContext, CGImage, CGImageAlphaInfo};
    let w = CGImage::width(Some(cg));
    let h = CGImage::height(Some(cg));
    if w == 0 || h == 0 {
        return Err("empty video frame".into());
    }
    let cs = CGColorSpace::new_device_rgb().ok_or_else(|| "no colorspace".to_string())?;
    let info = CGBitmapInfo(CGImageAlphaInfo::PremultipliedLast.0);
    let ctx_ptr = unsafe {
        cgbitmap_context_create(
            w,
            h,
            w * 4,
            CFRetained::as_ptr(&cs).as_ptr() as *const std::ffi::c_void,
            info.0,
        )
    }
    .ok_or_else(|| "no bitmap context".to_string())?;
    let ctx = unsafe {
        CFRetained::<CGContext>::from_raw(
            std::ptr::NonNull::new(ctx_ptr as *mut CGContext).unwrap(),
        )
    };
    let rect = objc2_core_foundation::CGRect::new(
        objc2_core_foundation::CGPoint::new(0.0, 0.0),
        objc2_core_foundation::CGSize::new(w as f64, h as f64),
    );
    unsafe {
        CGContext::draw_image(Some(&ctx), rect, Some(cg));
        let data = objc2_core_graphics::CGBitmapContextGetData(Some(&ctx)) as *const u8;
        if data.is_null() {
            return Err("no pixel buffer".into());
        }
        let slice = std::slice::from_raw_parts(data, w * h * 4);
        let mut out = slice.to_vec();
        for px in out.as_chunks_mut::<4>().0.iter_mut() {
            let a = px[3] as u32;
            if a > 0 && a < 255 {
                for c in px.iter_mut().take(3) {
                    *c = ((*c as u32 * 255) / a).min(255) as u8;
                }
            }
        }
        RgbaImage::from_raw(w as u32, h as u32, out).ok_or_else(|| "bad frame size".to_string())
    }
}

#[cfg(target_os = "macos")]
unsafe fn cgbitmap_context_create(
    w: usize,
    h: usize,
    stride: usize,
    space: *const std::ffi::c_void,
    info: u32,
) -> Option<*mut std::ffi::c_void> {
    #[link(name = "CoreGraphics", kind = "framework")]
    extern "C" {
        fn CGBitmapContextCreate(
            data: *mut std::ffi::c_void,
            width: usize,
            height: usize,
            bits_per_component: usize,
            bytes_per_row: usize,
            space: *const std::ffi::c_void,
            bitmap_info: u32,
        ) -> *mut std::ffi::c_void;
    }
    let ctx = CGBitmapContextCreate(std::ptr::null_mut(), w, h, 8, stride, space, info);
    (!ctx.is_null()).then_some(ctx)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_time_picks_ten_percent_in_bounds() {
        assert_eq!(frame_time(None), 0.5);
        assert_eq!(frame_time(Some(0.0)), 0.5);
        assert_eq!(frame_time(Some(1.0)), 0.2);
        assert!((frame_time(Some(20.0)) - 1.5).abs() < 1e-6);
        assert!((frame_time(Some(8.0)) - 0.8).abs() < 1e-6);
    }

    #[test]
    fn normalize_exif_date_handles_colons_and_rejects_garbage() {
        assert_eq!(
            normalize_exif_date("2026:12:23 11:14:51"),
            Some("2026-12-23 11:14:51".into())
        );
        assert_eq!(
            normalize_exif_date("2026-12-23 11:14:51"),
            Some("2026-12-23 11:14:51".into())
        );
        assert_eq!(
            normalize_exif_date("2026:12:23 11:14:51+04:00"),
            Some("2026-12-23 11:14:51".into())
        );
        assert_eq!(normalize_exif_date("0000:00:00 00:00:00"), None);
        assert_eq!(normalize_exif_date("not a date"), None);
        assert_eq!(normalize_exif_date(""), None);
    }

    fn push_u16(v: &mut Vec<u8>, x: u16, le: bool) {
        v.extend_from_slice(&if le { x.to_le_bytes() } else { x.to_be_bytes() });
    }
    fn push_u32(v: &mut Vec<u8>, x: u32, le: bool) {
        v.extend_from_slice(&if le { x.to_le_bytes() } else { x.to_be_bytes() });
    }

    /// TIFF with IFD0 DateTime (0x0132) and Exif sub-IFD DateTimeOriginal (0x9003).
    fn tiff_with_date(dto: &str, dt: &str) -> Vec<u8> {
        let le = true;
        let mut t: Vec<u8> = Vec::new();
        t.extend_from_slice(b"II");
        push_u16(&mut t, 42, le);
        push_u32(&mut t, 8, le);
        push_u16(&mut t, 2, le);
        // 0x0132 ASCII dt
        let dt_off = 8 + 2 + 2 * 12 + 4;
        let dto_off = dt_off + 20;
        let exif_ifd_off = dto_off + 20;
        push_u16(&mut t, 0x0132, le);
        push_u16(&mut t, 2, le);
        push_u32(&mut t, 20, le);
        push_u32(&mut t, dt_off as u32, le);
        push_u16(&mut t, 0x8769, le);
        push_u16(&mut t, 4, le);
        push_u32(&mut t, 1, le);
        push_u32(&mut t, exif_ifd_off as u32, le);
        push_u32(&mut t, 0, le);
        assert_eq!(t.len(), dt_off);
        let mut b = dt.as_bytes().to_vec();
        b.resize(20, 0);
        t.extend_from_slice(&b);
        assert_eq!(t.len(), dto_off);
        let mut b = dto.as_bytes().to_vec();
        b.resize(20, 0);
        t.extend_from_slice(&b);
        assert_eq!(t.len(), exif_ifd_off);
        push_u16(&mut t, 1, le);
        push_u16(&mut t, 0x9003, le);
        push_u16(&mut t, 2, le);
        push_u32(&mut t, 20, le);
        push_u32(&mut t, dto_off as u32, le);
        push_u32(&mut t, 0, le);
        let _ = dt_off;
        t
    }

    #[test]
    fn tiff_datetime_original_wins_over_ifd0_datetime() {
        let t = tiff_with_date("2026:12:23 11:14:51", "2026:01:02 03:04:05");
        assert_eq!(tiff_taken_at(&t), Some("2026-12-23 11:14:51".into()));
        // Raw TIFF bytes and a JPEG APP1 wrapper both work.
        assert_eq!(taken_at_from_bytes(&t), Some("2026-12-23 11:14:51".into()));
        let mut j = vec![0xFF, 0xD8, 0xFF, 0xE1];
        let seg_len = (t.len() + 8) as u16;
        j.extend_from_slice(&seg_len.to_be_bytes());
        j.extend_from_slice(b"Exif\x00\x00");
        j.extend_from_slice(&t);
        j.extend_from_slice(&[0xFF, 0xD9]);
        assert_eq!(taken_at_from_bytes(&j), Some("2026-12-23 11:14:51".into()));
    }

    #[test]
    fn tiff_minimal_layout_like_integration_fixture() {
        // header(8) | IFD0(18 @8: 1 entry -> Exif IFD @26) | Exif IFD(18 @26: 0x9003 -> 44) | date @44
        let mut t: Vec<u8> = Vec::new();
        let u16v = |v: &mut Vec<u8>, x: u16| v.extend_from_slice(&x.to_le_bytes());
        let u32v = |v: &mut Vec<u8>, x: u32| v.extend_from_slice(&x.to_le_bytes());
        t.extend_from_slice(b"II");
        u16v(&mut t, 42);
        u32v(&mut t, 8);
        u16v(&mut t, 1);
        u16v(&mut t, 0x8769);
        u16v(&mut t, 4);
        u32v(&mut t, 1);
        u32v(&mut t, 26);
        u32v(&mut t, 0);
        u16v(&mut t, 1);
        u16v(&mut t, 0x9003);
        u16v(&mut t, 2);
        u32v(&mut t, 20);
        u32v(&mut t, 44);
        u32v(&mut t, 0);
        assert_eq!(t.len(), 44);
        let mut d = b"2025:03:04 05:06:07".to_vec();
        d.resize(20, 0);
        t.extend_from_slice(&d);
        assert_eq!(tiff_taken_at(&t), Some("2025-03-04 05:06:07".into()));
    }

    #[test]
    fn heic_exif_item_date_is_found() {
        // HEIC-like container: ftyp header + "Exif\0\0" item carrying a TIFF block.
        let t = tiff_with_date("2025:07:04 09:08:07", "2025:01:01 00:00:00");
        let mut b: Vec<u8> = Vec::new();
        b.extend_from_slice(&[0, 0, 0, 0x18]);
        b.extend_from_slice(b"ftypheic");
        b.extend_from_slice(&[0u8; 12]);
        b.extend_from_slice(b"Exif\x00\x00");
        b.extend_from_slice(&[0u8; 16]);
        b.extend_from_slice(&t);
        assert_eq!(taken_at_from_bytes(&b), Some("2025-07-04 09:08:07".into()));
    }

    fn mp4_with_mvhd(timescale: u32, duration: u32) -> Vec<u8> {
        let mut mvhd = Vec::new();
        mvhd.extend_from_slice(&0u32.to_be_bytes()); // version 0 + flags
        mvhd.extend_from_slice(&[0u8; 8]); // creation/modification
        mvhd.extend_from_slice(&timescale.to_be_bytes());
        mvhd.extend_from_slice(&duration.to_be_bytes());
        mvhd.extend_from_slice(&[0u8; 80]);
        let mut moov = Vec::new();
        moov.extend_from_slice(&((8 + mvhd.len()) as u32).to_be_bytes());
        moov.extend_from_slice(b"mvhd");
        moov.extend_from_slice(&mvhd);
        let mut ftyp = Vec::new();
        ftyp.extend_from_slice(&20u32.to_be_bytes());
        ftyp.extend_from_slice(b"ftypisom");
        ftyp.extend_from_slice(&[0u8; 8]);
        let mut out = Vec::new();
        out.extend_from_slice(&ftyp);
        out.extend_from_slice(&((8 + moov.len()) as u32).to_be_bytes());
        out.extend_from_slice(b"moov");
        out.extend_from_slice(&moov);
        out
    }

    #[test]
    fn mp4_duration_reads_mvhd_timescale() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("v.mp4");
        std::fs::write(&p, mp4_with_mvhd(1000, 12_340)).unwrap();
        let dur = mp4_duration(&p).unwrap();
        assert!((dur - 12.34).abs() < 0.01, "{dur}");
    }

    #[test]
    fn mp4_duration_v1_and_trailing_moov() {
        // version 1 mvhd + moov placed after an mdat payload (non-faststart)
        let mut mvhd = Vec::new();
        mvhd.push(1u8);
        mvhd.extend_from_slice(&[0u8; 3]);
        mvhd.extend_from_slice(&[0u8; 16]); // creation/modification (64-bit)
        mvhd.extend_from_slice(&90000u32.to_be_bytes());
        mvhd.extend_from_slice(&(90000u64 * 5).to_be_bytes());
        mvhd.extend_from_slice(&[0u8; 80]);
        let mut moov = Vec::new();
        moov.extend_from_slice(&((8 + mvhd.len()) as u32).to_be_bytes());
        moov.extend_from_slice(b"mvhd");
        moov.extend_from_slice(&mvhd);
        let mut out = Vec::new();
        // mdat with 1000 bytes of filler
        out.extend_from_slice(&(8u32 + 1000).to_be_bytes());
        out.extend_from_slice(b"mdat");
        out.extend_from_slice(&vec![0u8; 1000]);
        out.extend_from_slice(&((8 + moov.len()) as u32).to_be_bytes());
        out.extend_from_slice(b"moov");
        out.extend_from_slice(&moov);
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("v.mov");
        std::fs::write(&p, &out).unwrap();
        let dur = mp4_duration(&p).unwrap();
        assert!((dur - 5.0).abs() < 0.02, "{dur}");
    }

    #[test]
    fn webm_duration_reads_ebml_segment_info() {
        // EBML header, then Segment { Info { TimecodeScale=1000000, Duration=4500.0 } }
        fn id_len(id: u64) -> Vec<u8> {
            let bytes = id.to_be_bytes();
            let start = bytes.iter().position(|b| *b != 0).unwrap_or(3);
            bytes[start..].to_vec()
        }
        fn size(n: usize) -> Vec<u8> {
            // 1-byte size for n < 127
            if n < 127 {
                vec![0x80 | n as u8]
            } else {
                vec![0x40 | (n >> 8) as u8, (n & 0xFF) as u8]
            }
        }
        fn el(id: u64, body: &[u8]) -> Vec<u8> {
            let mut v = id_len(id);
            v.extend_from_slice(&size(body.len()));
            v.extend_from_slice(body);
            v
        }
        let ebml = el(0x1A45DFA3, &[0x42, 0x86, 0x81, 0x01]);
        let scale = 1_000_000u32;
        let mut info = el(0x2AD7B1, &scale.to_be_bytes());
        info.extend_from_slice(&el(0xA3, b"webm"));
        info.extend_from_slice(&el(0x4489, &4500.0f32.to_be_bytes()));
        let info_el = el(0x1549A966, &info);
        let seg = el(0x18538067, &info_el);
        let mut file = Vec::new();
        file.extend_from_slice(&ebml);
        file.extend_from_slice(&seg);
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("v.webm");
        std::fs::write(&p, &file).unwrap();
        let dur = ebml_duration(&p).unwrap();
        assert!((dur - 4.5).abs() < 0.01, "{dur}");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn video_frame_fixture_extracts_on_macos() {
        let p =
            std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/tiny.mp4");
        if !p.exists() {
            return;
        }
        let img = video_frame(&p, 0.2, 160).expect("extract frame from tiny.mp4");
        assert!(
            img.width() > 0 && img.height() > 0,
            "{}x{}",
            img.width(),
            img.height()
        );
        assert!(img.width() <= 160 && img.height() <= 160);
        // The frame is not all-black/garbage: it has some non-zero pixels.
        assert!(img.as_raw().iter().any(|b| *b > 0));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn heic_fixture_decodes_on_macos() {
        let p =
            std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/tiny.heic");
        if !p.exists() {
            return;
        }
        let (img, _) = decode_image(&p).expect("decode tiny.heic");
        assert!(img.width() > 0 && img.height() > 0);
    }
}
