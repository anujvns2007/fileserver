//! Photo/video location metadata: coordinates from EXIF GPS, XMP GPS tags and
//! QuickTime `©xyz` / ISO 6709 atoms (Samsung Motion Photos embed an MP4 in the
//! JPEG), offline reverse geocoding from a bundled gazetteer, and the per-hash
//! geo store (`<dest>/search/geo.jsonl`).

use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

// GeoNames cities15000 (CC BY 4.0) and Natural Earth 110m admin-0 borders (public domain),
// trimmed to tab-separated columns by scripts or the build step (see assets/geo/README).
const CITIES_TSV: &str = include_str!("../../assets/geo/cities.tsv");
const COUNTRIES_TSV: &str = include_str!("../../assets/geo/countries.tsv");

/// Coordinates + resolved place names for one file.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GeoPlace {
    pub lat: f64,
    pub lon: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub city: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub country: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cc: Option<String>,
    /// Human label: "Tbilisi, Georgia" or "Georgia".
    pub label: String,
    /// Country key used for grouping (e.g. "georgia", or the cc when non-ASCII).
    pub key: String,
}

/// One geo record per hash in `geo.jsonl` (last wins). `place: None` caches
/// "this file has no usable location metadata" so backfill does not rescan it.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct GeoRec {
    pub hash: String,
    #[serde(default)]
    pub place: Option<GeoPlace>,
}

pub fn is_photo_or_video(name: &str) -> bool {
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

fn valid_coords(lat: f64, lon: f64) -> bool {
    lat.is_finite()
        && lon.is_finite()
        && (-90.0..=90.0).contains(&lat)
        && (-180.0..=180.0).contains(&lon)
        && !(lat.abs() < 1e-6 && lon.abs() < 1e-6)
}

// ---------------------------------------------------------------------------
// Coordinate extraction
// ---------------------------------------------------------------------------

/// Coordinates embedded in a photo or video file, or None. Checks EXIF/TIFF GPS
/// first, then scans the bytes for QuickTime ISO 6709 atoms (`©xyz`,
/// `com.apple.quicktime.location.ISO6709`) — the place Samsung Motion Photos
/// store GPS while zeroing the JPEG EXIF GPS IFD.
pub fn extract_coords(path: &Path) -> Option<(f64, f64)> {
    // read_to_end appends: start empty, cap the read, take the first 512 KiB.
    let mut head = Vec::new();
    std::fs::File::open(path)
        .ok()?
        .take(512 * 1024)
        .read_to_end(&mut head)
        .ok()?;
    if let Some(p) = header_coords(&head) {
        return Some(p);
    }
    scan_iso6709(path)
}

fn header_coords(bytes: &[u8]) -> Option<(f64, f64)> {
    if let Some(p) = jpeg_exif_gps(bytes) {
        return Some(p);
    }
    if bytes.len() >= 8 && (&bytes[..2] == b"II" || &bytes[..2] == b"MM") {
        if let Some(p) = parse_tiff_gps(bytes) {
            return Some(p);
        }
    }
    if let Ok(text) = std::str::from_utf8(bytes) {
        if let Some(p) = xmp_gps(text) {
            return Some(p);
        }
    }
    None
}

fn jpeg_exif_gps(bytes: &[u8]) -> Option<(f64, f64)> {
    if bytes.len() < 4 || bytes[0] != 0xFF || bytes[1] != 0xD8 {
        return None;
    }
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
                if let Some(p) = parse_tiff_gps(&seg[6..]) {
                    return Some(p);
                }
            }
        }
        i += 2 + len;
    }
    None
}

/// Parse a TIFF/EXIF block (starts at the byte order mark) and resolve its GPS IFD.
pub fn parse_tiff_gps(t: &[u8]) -> Option<(f64, f64)> {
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
    let mut gps = None;
    for i in 0..n0 {
        let e = ifd0.checked_add(2)?.checked_add(i.checked_mul(12)?)?;
        if u16_at(e)? == 0x8825 {
            gps = Some(u32_at(e + 8)? as usize);
            break;
        }
    }
    let gps = gps?;
    let gn = u16_at(gps)? as usize;
    let mut lat_ref = None;
    let mut lon_ref = None;
    let mut lat: Option<[f64; 3]> = None;
    let mut lon: Option<[f64; 3]> = None;
    for i in 0..gn {
        let e = gps.checked_add(2)?.checked_add(i.checked_mul(12)?)?;
        let tag = u16_at(e)?;
        let typ = u16_at(e + 2)?;
        let cnt = u32_at(e + 4)? as usize;
        match tag {
            1 | 3 => {
                let s = if cnt <= 4 {
                    t.get(e + 8..e + 8 + cnt.min(4))?
                } else {
                    let o = u32_at(e + 8)? as usize;
                    t.get(o..o.checked_add(cnt)?)?
                };
                let ch = s.first().copied().unwrap_or(b' ') as char;
                if tag == 1 {
                    lat_ref = Some(ch);
                } else {
                    lon_ref = Some(ch);
                }
            }
            2 | 4 => {
                if typ != 5 {
                    continue;
                }
                let o = u32_at(e + 8)? as usize;
                let mut ds = [0.0f64; 3];
                for (j, slot) in ds.iter_mut().enumerate().take(cnt.min(3)) {
                    let num = u32_at(o + j * 8)? as f64;
                    let den = u32_at(o + j * 8 + 4)? as f64;
                    if den != 0.0 {
                        *slot = num / den;
                    }
                }
                if tag == 2 {
                    lat = Some(ds);
                } else {
                    lon = Some(ds);
                }
            }
            _ => {}
        }
    }
    let (la, lo) = (lat?, lon?);
    let mut latd = la[0] + la[1] / 60.0 + la[2] / 3600.0;
    let mut lond = lo[0] + lo[1] / 60.0 + lo[2] / 3600.0;
    if lat_ref == Some('S') {
        latd = -latd;
    }
    if lon_ref == Some('W') {
        lond = -lond;
    }
    valid_coords(latd, lond).then_some((latd, lond))
}

/// ISO 6709 point like "+41.7141+044.8403/" or "+41.7141+044.8403+000.000/".
/// Also accepts the DDMM/DDDMM form (e.g. "+4130+04425/"): four/five integer
/// digits before the sign mean degrees+minutes.
pub fn parse_iso6709(s: &str) -> Option<(f64, f64)> {
    let bytes = s.as_bytes();
    let mut i = 0usize;
    // Returns (value, integer_digits, has_decimal).
    let num = |i: &mut usize| -> Option<(f64, usize, bool)> {
        let start = *i;
        if *i >= bytes.len() || (bytes[*i] != b'+' && bytes[*i] != b'-') {
            return None;
        }
        *i += 1;
        let ds = *i;
        while *i < bytes.len() && bytes[*i].is_ascii_digit() {
            *i += 1;
        }
        let digits = *i - ds;
        if digits == 0 {
            return None;
        }
        let mut dec = false;
        if *i < bytes.len() && bytes[*i] == b'.' {
            dec = true;
            *i += 1;
            let fs = *i;
            while *i < bytes.len() && bytes[*i].is_ascii_digit() {
                *i += 1;
            }
            if *i == fs {
                return None;
            }
        }
        let v: f64 = s[start..*i].parse().ok()?;
        Some((v, digits, dec))
    };
    let (lat_raw, lat_digits, lat_dec) = num(&mut i)?;
    let (lon_raw, lon_digits, lon_dec) = num(&mut i)?;
    // A coordinate pair ends at '/' or a terminator (altitude may follow).
    if i < bytes.len() {
        let c = bytes[i];
        if c != b'/' && c != b'+' && c != b'-' && c != 0 && !c.is_ascii_whitespace() {
            return None;
        }
    }
    let dms = |raw: f64, digits: usize, dec: bool, deg_digits: usize| -> f64 {
        if !dec && digits == deg_digits + 2 {
            let sign = if raw < 0.0 { -1.0 } else { 1.0 };
            let a = raw.abs();
            sign * ((a / 100.0).floor() + (a % 100.0) / 60.0)
        } else {
            raw
        }
    };
    let lat = dms(lat_raw, lat_digits, lat_dec, 2);
    let lon = dms(lon_raw, lon_digits, lon_dec, 3);
    valid_coords(lat, lon).then_some((lat, lon))
}

/// Scan a file in overlapping windows for QuickTime location markers and parse
/// the ISO 6709 string that follows them.
fn scan_iso6709(path: &Path) -> Option<(f64, f64)> {
    const CHUNK: usize = 4 << 20;
    const OVERLAP: usize = 256;
    let mut f = std::fs::File::open(path).ok()?;
    let mut tail: Vec<u8> = Vec::new();
    let mut buf = vec![0u8; CHUNK];
    let mut total = 0u64;
    loop {
        let n = f.read(&mut buf).ok()?;
        if n == 0 {
            break;
        }
        total += n as u64;
        let mut window = Vec::with_capacity(tail.len() + n);
        window.extend_from_slice(&tail);
        window.extend_from_slice(&buf[..n]);
        if let Some(p) = iso6709_in(&window) {
            return Some(p);
        }
        if total > 512 * 1024 * 1024 {
            break;
        }
        let keep = window.len().min(OVERLAP);
        tail = window[window.len() - keep..].to_vec();
    }
    None
}

fn iso6709_in(window: &[u8]) -> Option<(f64, f64)> {
    const LOOK: usize = 120;
    const MARKERS: [&[u8]; 3] = [
        b"\xa9xyz",
        b"com.apple.quicktime.location.ISO6709",
        b"GPSCoordinates",
    ];
    let limit = window.len();
    for marker in MARKERS {
        let mut from = 0usize;
        while from < limit {
            let Some(pos) = find_sub(&window[from..limit], marker) else {
                break;
            };
            let at = from + pos;
            let s = at + marker.len();
            let end = window.len().min(s + LOOK);
            let slice = &window[s..end];
            // The value starts with a signed latitude somewhere in the window
            // (a box header or data-atom size sits between marker and payload).
            for (k, b) in slice.iter().enumerate() {
                if *b == b'+' || *b == b'-' {
                    // Binary bytes after the coordinate (box sizes, following atoms)
                    // are not UTF-8: parse the ASCII prefix up to the first non-ASCII
                    // byte so the terminator check still applies.
                    let ascii: String = slice[k..]
                        .iter()
                        .take_while(|b| **b < 0x80)
                        .map(|b| *b as char)
                        .collect();
                    if let Some(p) = parse_iso6709(&ascii) {
                        return Some(p);
                    }
                }
            }
            from = at + 1;
        }
    }
    None
}

fn find_sub(hay: &[u8], needle: &[u8]) -> Option<usize> {
    let n = needle.len();
    if n == 0 || hay.len() < n {
        return None;
    }
    let first = needle[0];
    let mut i = 0usize;
    let last = hay.len() - n;
    while i <= last {
        if hay[i] == first && &hay[i..i + n] == needle {
            return Some(i);
        }
        i += 1;
    }
    None
}

fn xmp_gps(text: &str) -> Option<(f64, f64)> {
    let lat_s = xml_attr_or_elem(text, "GPSLatitude")?;
    let lon_s = xml_attr_or_elem(text, "GPSLongitude")?;
    let lat = parse_xmp_coord(&lat_s, true)?;
    let lon = parse_xmp_coord(&lon_s, false)?;
    valid_coords(lat, lon).then_some((lat, lon))
}

fn xml_attr_or_elem(text: &str, name: &str) -> Option<String> {
    let mut from = 0usize;
    while let Some(pos) = text[from..].find(name) {
        let at = from + pos + name.len();
        let rest = &text[at..];
        let trimmed = rest.trim_start();
        if let Some(after_eq) = trimmed.strip_prefix('=') {
            let v = after_eq.trim_start();
            let quote = v.chars().next()?;
            if quote == '"' || quote == '\'' {
                let body = &v[1..];
                let end = body.find(quote)?;
                return Some(body[..end].to_string());
            }
        } else if let Some(after_gt) = trimmed.strip_prefix('>') {
            let end = after_gt.find('<')?;
            return Some(after_gt[..end].trim().to_string());
        }
        from = at;
    }
    None
}

/// XMP coordinate: "41,42.846N", "41,42,50.76N", "41.7141", "41 deg 42' 50.76\" N".
fn parse_xmp_coord(s: &str, is_lat: bool) -> Option<f64> {
    let t = s.trim();
    if t.is_empty() {
        return None;
    }
    let mut sign = 1.0f64;
    let last = t.chars().last()?.to_ascii_uppercase();
    let mut body = t;
    if last == 'N' || last == 'E' || last == 'S' || last == 'W' {
        if last == 'S' || last == 'W' {
            sign = -1.0;
        }
        body = t[..t.len() - last.len_utf8()].trim();
    }
    let mut parts: Vec<f64> = Vec::new();
    let mut cur = String::new();
    for ch in body.chars() {
        if ch.is_ascii_digit() || ch == '.' || (ch == '-' && cur.is_empty()) {
            cur.push(ch);
        } else if !cur.is_empty() {
            parts.push(cur.parse().ok()?);
            cur.clear();
        }
    }
    if !cur.is_empty() {
        parts.push(cur.parse().ok()?);
    }
    if parts.is_empty() {
        return None;
    }
    let mut v = parts[0];
    if parts.len() > 1 {
        v += parts[1] / 60.0;
    }
    if parts.len() > 2 {
        v += parts[2] / 3600.0;
    }
    let v = sign * v.abs();
    let _ = is_lat;
    Some(v)
}

// ---------------------------------------------------------------------------
// Offline reverse geocoding (bundled gazetteer)
// ---------------------------------------------------------------------------

struct City {
    name: String,
    lat: f64,
    lon: f64,
    cc: String,
}

struct Country {
    cc: String,
    name: String,
    /// polygons → rings → (lon, lat) points
    polys: Vec<Vec<Vec<(f64, f64)>>>,
}

struct Gazetteer {
    cities: Vec<City>,
    countries: Vec<Country>,
    cc_names: HashMap<String, String>,
}

static GAZ: OnceLock<Gazetteer> = OnceLock::new();

fn gazetteer() -> &'static Gazetteer {
    GAZ.get_or_init(|| {
        let mut cc_names: HashMap<String, String> = HashMap::new();
        let mut countries: Vec<Country> = Vec::new();
        for line in COUNTRIES_TSV.lines() {
            if line.starts_with('#') || line.trim().is_empty() {
                continue;
            }
            let f: Vec<&str> = line.split('\t').collect();
            if f.len() < 2 {
                continue;
            }
            let cc = f[0].to_string();
            let name = f[1].to_string();
            cc_names.insert(cc.clone(), name.clone());
            let mut polys = Vec::new();
            if let Some(poly_str) = f.get(2) {
                for p in poly_str.split(" ; ") {
                    let mut rings = Vec::new();
                    for r in p.split('|') {
                        let pts: Vec<(f64, f64)> = r
                            .split_whitespace()
                            .filter_map(|pair| {
                                let (x, y) = pair.split_once(',')?;
                                Some((x.parse().ok()?, y.parse().ok()?))
                            })
                            .collect();
                        if pts.len() >= 3 {
                            rings.push(pts);
                        }
                    }
                    if !rings.is_empty() {
                        polys.push(rings);
                    }
                }
            }
            countries.push(Country { cc, name, polys });
        }
        let mut cities = Vec::new();
        for line in CITIES_TSV.lines() {
            if line.starts_with('#') || line.trim().is_empty() {
                continue;
            }
            let f: Vec<&str> = line.split('\t').collect();
            if f.len() < 4 {
                continue;
            }
            let (Ok(lat), Ok(lon)) = (f[1].parse::<f64>(), f[2].parse::<f64>()) else {
                continue;
            };
            cities.push(City {
                name: f[0].to_string(),
                lat,
                lon,
                cc: f[3].to_string(),
            });
        }
        Gazetteer {
            cities,
            countries,
            cc_names,
        }
    })
}

/// Great-circle distance in km.
pub fn haversine_km(lat1: f64, lon1: f64, lat2: f64, lon2: f64) -> f64 {
    const R: f64 = 6371.0;
    let (p1, p2) = (lat1.to_radians(), lat2.to_radians());
    let dp = (lat2 - lat1).to_radians();
    let dl = (lon2 - lon1).to_radians();
    let h = (dp / 2.0).sin().powi(2) + p1.cos() * p2.cos() * (dl / 2.0).sin().powi(2);
    2.0 * R * h.sqrt().asin()
}

fn in_ring(x: f64, y: f64, ring: &[(f64, f64)]) -> bool {
    let mut inside = false;
    let n = ring.len();
    let mut j = n - 1;
    for i in 0..n {
        let (xi, yi) = ring[i];
        let (xj, yj) = ring[j];
        if (yi > y) != (yj > y) && x < (xj - xi) * (y - yi) / (yj - yi) + xi {
            inside = !inside;
        }
        j = i;
    }
    inside
}

fn in_polys(lon: f64, lat: f64, polys: &[Vec<Vec<(f64, f64)>>]) -> bool {
    for rings in polys {
        if in_ring(lon, lat, &rings[0]) && !rings[1..].iter().any(|h| in_ring(lon, lat, h)) {
            return true;
        }
    }
    false
}

fn slug_key(name: &str, cc: &str) -> String {
    if !name.is_ascii() {
        return cc.to_ascii_lowercase();
    }
    let mut out = String::new();
    let mut sep = false;
    for c in name.chars() {
        if c.is_ascii_alphanumeric() {
            if sep && !out.is_empty() {
                out.push('-');
            }
            sep = false;
            out.push(c.to_ascii_lowercase());
        } else {
            sep = true;
        }
    }
    if out.is_empty() {
        cc.to_ascii_lowercase()
    } else {
        out
    }
}

/// Resolve coordinates to a place: nearest city within 100 km (city + country),
/// otherwise the country polygon containing the point, otherwise None (open sea).
pub fn place_for(lat: f64, lon: f64) -> Option<GeoPlace> {
    let g = gazetteer();
    let mut best: Option<(f64, &City)> = None;
    for c in &g.cities {
        let d = haversine_km(lat, lon, c.lat, c.lon);
        if best.map(|(bd, _)| d < bd).unwrap_or(true) {
            best = Some((d, c));
        }
    }
    if let Some((d, c)) = best {
        if d <= 100.0 {
            let country = g
                .cc_names
                .get(&c.cc)
                .cloned()
                .unwrap_or_else(|| c.cc.clone());
            let key = slug_key(&country, &c.cc);
            return Some(GeoPlace {
                lat,
                lon,
                city: Some(c.name.clone()),
                country: Some(country.clone()),
                cc: Some(c.cc.clone()),
                label: format!("{}, {}", c.name, country),
                key,
            });
        }
    }
    for co in &g.countries {
        if in_polys(lon, lat, &co.polys) {
            return Some(GeoPlace {
                lat,
                lon,
                city: None,
                country: Some(co.name.clone()),
                cc: Some(co.cc.clone()),
                label: co.name.clone(),
                key: slug_key(&co.name, &co.cc),
            });
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Per-hash geo store
// ---------------------------------------------------------------------------

pub struct GeoStore {
    path: PathBuf,
    recs: HashMap<String, GeoRec>,
}

impl GeoStore {
    pub fn open(dest: &Path) -> Self {
        let dir = dest.join("search");
        let path = dir.join("geo.jsonl");
        let mut recs = HashMap::new();
        if let Ok(text) = std::fs::read_to_string(&path) {
            for line in text.lines() {
                if let Ok(rec) = serde_json::from_str::<GeoRec>(line) {
                    recs.insert(rec.hash.clone(), rec);
                }
            }
        }
        GeoStore { path, recs }
    }

    pub fn has(&self, hash: &str) -> bool {
        self.recs.contains_key(hash)
    }

    pub fn place(&self, hash: &str) -> Option<&GeoPlace> {
        self.recs.get(hash).and_then(|r| r.place.as_ref())
    }

    pub fn records(&self) -> impl Iterator<Item = &GeoRec> {
        self.recs.values()
    }

    /// Store the geo result for one hash (appends last-wins + fsync).
    pub fn set(&mut self, hash: &str, place: Option<GeoPlace>) -> std::io::Result<()> {
        let rec = GeoRec {
            hash: hash.to_string(),
            place,
        };
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let line = serde_json::to_string(&rec).map_err(std::io::Error::other)?;
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)?;
        writeln!(f, "{line}")?;
        f.sync_all()?;
        self.recs.insert(hash.to_string(), rec);
        Ok(())
    }

    pub fn remove_many(&mut self, hashes: &[String]) -> usize {
        let mut n = 0usize;
        for h in hashes {
            if self.recs.remove(h).is_some() {
                n += 1;
            }
        }
        if n > 0 {
            if let Err(e) = self.rewrite() {
                tracing::warn!("search: geo store rewrite failed: {e}");
            }
        }
        n
    }

    fn rewrite(&self) -> std::io::Result<()> {
        use std::io::Write;
        if let Some(dir) = self.path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let mut out = String::new();
        for rec in self.recs.values() {
            if let Ok(line) = serde_json::to_string(rec) {
                out.push_str(&line);
                out.push('\n');
            }
        }
        let tmp = self.path.with_extension("jsonl.tmp");
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(out.as_bytes())?;
        f.sync_all()?;
        std::fs::rename(&tmp, &self.path)?;
        Ok(())
    }
}

/// Hashes in the on-disk geo store whose place matches any of `places`
/// (key, city, country or label, case-insensitive) — used by the degraded
/// `--no-search` path where no SearchEngine exists.
pub fn places_hashes(
    dest: &Path,
    places: &[String],
    visible: &std::collections::HashMap<String, String>,
    devices: &[String],
) -> std::collections::HashSet<String> {
    let wants: Vec<String> = places.iter().map(|p| p.to_lowercase()).collect();
    let gs = GeoStore::open(dest);
    let mut out = std::collections::HashSet::new();
    if wants.is_empty() || !gs.path.exists() {
        return out;
    }
    for rec in gs.records() {
        let Some(p) = &rec.place else {
            continue;
        };
        if !visible.contains_key(&rec.hash) {
            continue;
        }
        if !devices.is_empty() && !devices.iter().any(|d| visible.get(&rec.hash) == Some(d)) {
            continue;
        }
        let city = p.city.as_deref().unwrap_or("").to_lowercase();
        let country = p.country.as_deref().unwrap_or("").to_lowercase();
        let label = p.label.to_lowercase();
        if wants.iter().any(|w| {
            *w == p.key.to_lowercase()
                || *w == city
                || *w == country
                || *w == label
                || p.key.to_lowercase().starts_with(&format!("{w}-"))
        }) {
            out.insert(rec.hash.clone());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn push_u16(v: &mut Vec<u8>, x: u16, le: bool) {
        v.extend_from_slice(&if le { x.to_le_bytes() } else { x.to_be_bytes() });
    }
    fn push_u32(v: &mut Vec<u8>, x: u32, le: bool) {
        v.extend_from_slice(&if le { x.to_le_bytes() } else { x.to_be_bytes() });
    }

    /// Minimal TIFF block with IFD0 pointing at a GPS IFD (lat/lon DMS rationals).
    fn tiff_gps(lat: [u32; 6], lon: [u32; 6]) -> Vec<u8> {
        // layout: header(8) ifd0(2 + 1*12 + 4) gps(2 + 4*12 + 4) values
        let le = true;
        let mut t = Vec::new();
        t.extend_from_slice(b"II");
        push_u16(&mut t, 42, le);
        push_u32(&mut t, 8, le); // ifd0 offset
        push_u16(&mut t, 1, le); // 1 entry
        push_u16(&mut t, 0x8825, le);
        push_u16(&mut t, 4, le);
        push_u32(&mut t, 1, le);
        let gps_off = 8 + 2 + 12 + 4;
        push_u32(&mut t, gps_off as u32, le);
        push_u32(&mut t, 0, le); // next IFD
        assert_eq!(t.len(), gps_off);
        // GPS IFD: 4 entries: lat ref, lat, lon ref, lon
        push_u16(&mut t, 4, le);
        // ref: ASCII inline 'N\0'
        push_u16(&mut t, 1, le);
        push_u16(&mut t, 2, le);
        push_u32(&mut t, 2, le);
        t.extend_from_slice(b"N\0\0\0");
        // lat rationals
        push_u16(&mut t, 2, le);
        push_u16(&mut t, 5, le);
        push_u32(&mut t, 3, le);
        let vals_off = gps_off + 2 + 4 * 12 + 4;
        push_u32(&mut t, vals_off as u32, le);
        // lon ref
        push_u16(&mut t, 3, le);
        push_u16(&mut t, 2, le);
        push_u32(&mut t, 2, le);
        t.extend_from_slice(b"E\0\0\0");
        // lon rationals
        push_u16(&mut t, 4, le);
        push_u16(&mut t, 5, le);
        push_u32(&mut t, 3, le);
        let vals_lon_off = vals_off + 6 * 4 + 4;
        push_u32(&mut t, vals_lon_off as u32, le);
        push_u32(&mut t, 0, le);
        assert_eq!(t.len(), vals_off);
        for x in lat {
            push_u32(&mut t, x, le);
        }
        push_u32(&mut t, 0, le); // pad so lon offset matches (6*4 + 4)
        assert_eq!(t.len(), vals_lon_off);
        for x in lon {
            push_u32(&mut t, x, le);
        }
        t
    }

    fn jpeg_with_exif(tiff: &[u8]) -> Vec<u8> {
        let mut j = vec![0xFF, 0xD8];
        let mut seg = b"Exif\x00\x00".to_vec();
        seg.extend_from_slice(tiff);
        j.extend_from_slice(&[0xFF, 0xE1]);
        let len = (seg.len() + 2) as u16;
        j.extend_from_slice(&len.to_be_bytes());
        j.extend_from_slice(&seg);
        j.extend_from_slice(&[0xFF, 0xD9]);
        j
    }

    #[test]
    fn iso6709_parses_signed_degrees_and_dms() {
        assert_eq!(
            parse_iso6709("+41.7141+044.8403/"),
            Some((41.7141, 44.8403))
        );
        assert_eq!(
            parse_iso6709("+41.7141+044.8403+000.000/"),
            Some((41.7141, 44.8403))
        );
        assert_eq!(
            parse_iso6709("-33.8688+151.2093/"),
            Some((-33.8688, 151.2093))
        );
        // DDMM / DDDMM form
        let p = parse_iso6709("+4130+04425/").unwrap();
        assert!((p.0 - 41.5).abs() < 1e-6 && (p.1 - 44.416666).abs() < 1e-4);
        assert_eq!(parse_iso6709("not a coordinate"), None);
    }

    #[test]
    fn exif_gps_parses_and_ignores_zeroed_gps() {
        let lat = [41, 1, 1, 1, 42, 100];
        let lon = [44, 1, 1, 1, 50, 100];
        let t = tiff_gps(lat, lon);
        let j = jpeg_with_exif(&t);
        let p = jpeg_exif_gps(&j).expect("gps");
        assert!(
            (p.0 - (41.0 + 1.0 / 60.0 + 0.42 / 3600.0)).abs() < 1e-6,
            "{p:?}"
        );
        assert!(
            (p.1 - (44.0 + 1.0 / 60.0 + 0.50 / 3600.0)).abs() < 1e-6,
            "{p:?}"
        );
        // Zeroed GPS IFD (denominators 0) is rejected so the atom scan can run.
        let zero = tiff_gps([0, 0, 0, 1, 0, 1], [0, 0, 0, 1, 0, 1]);
        assert_eq!(jpeg_exif_gps(&jpeg_with_exif(&zero)), None);
    }

    #[test]
    fn exif_gps_is_found_from_a_file_path() {
        // Regression: the head buffer used to be pre-filled with zeros so
        // read_to_end appended after it and truncate left only zeros.
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("gps.jpg");
        let t = tiff_gps([41, 1, 1, 1, 42, 100], [44, 1, 1, 1, 50, 100]);
        std::fs::write(&p, jpeg_with_exif(&t)).unwrap();
        let got = extract_coords(&p).expect("exif gps from file");
        assert!((got.0 - 41.016783).abs() < 1e-4, "{got:?}");
        assert!((got.1 - 44.016806).abs() < 1e-4, "{got:?}");
    }

    #[test]
    fn motion_photo_xyz_atom_yields_coordinates() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("motion.jpg");
        let mut bytes = jpeg_with_exif(&tiff_gps([0, 0, 0, 1, 0, 1], [0, 0, 0, 1, 0, 1]));
        // Embedded MP4 udta ©xyz atom: [size][©xyz][payload]
        let payload = b"+41.7141+044.8403/";
        let mut atom = Vec::new();
        atom.extend_from_slice(&(8 + payload.len() as u32 + 1).to_be_bytes());
        atom.extend_from_slice(b"\xa9xyz");
        atom.extend_from_slice(payload);
        atom.push(0);
        bytes.extend_from_slice(&atom);
        bytes.extend_from_slice(&[0u8; 4096]);
        std::fs::write(&p, &bytes).unwrap();
        assert_eq!(extract_coords(&p), Some((41.7141, 44.8403)));
        // A short file (smaller than the look-ahead window) must still be scanned.
        let small = d.path().join("small.jpg");
        std::fs::write(&small, &bytes[..bytes.len() - 4096]).unwrap();
        assert_eq!(extract_coords(&small), Some((41.7141, 44.8403)));
    }

    #[test]
    fn xmp_gps_attributes_parse() {
        let xmp =
            r#"<rdf:Description exif:GPSLatitude="41,42.846N" exif:GPSLongitude="44,50.418E"/>"#;
        let p = xmp_gps(xmp).unwrap();
        assert!((p.0 - (41.0 + 42.846 / 60.0)).abs() < 1e-4);
        assert!((p.1 - (44.0 + 50.418 / 60.0)).abs() < 1e-4);
        let xmp2 = r#"<exif:GPSLatitude>24.5025</exif:GPSLatitude><exif:GPSLongitude>54.3907</exif:GPSLongitude>"#;
        assert_eq!(xmp_gps(xmp2), Some((24.5025, 54.3907)));
        assert_eq!(xmp_gps("no gps here"), None);
    }

    #[test]
    fn reverse_geocoding_resolves_tbilisi_georgia_and_abu_dhabi() {
        let t = place_for(41.7141, 44.8403).unwrap();
        assert_eq!(t.city.as_deref(), Some("Tbilisi"));
        assert_eq!(t.country.as_deref(), Some("Georgia"));
        assert_eq!(t.label, "Tbilisi, Georgia");
        assert_eq!(t.key, "georgia");
        let u = place_for(24.5025, 54.3907).unwrap();
        assert_eq!(u.country.as_deref(), Some("United Arab Emirates"));
        // Open ocean: no place.
        assert!(place_for(0.0, -30.0).is_none());
    }

    /// Scans every media file under FILESERVER_TEST_GEO_DIR and prints the resolved
    /// places; run manually: FILESERVER_TEST_GEO_DIR=~/PhotoSync/devices cargo test --lib geo_scan -- --ignored --nocapture
    #[test]
    #[ignore]
    fn geo_scan_real_media_dir() {
        let root = std::env::var("FILESERVER_TEST_GEO_DIR").expect("FILESERVER_TEST_GEO_DIR");
        let mut seen = std::collections::BTreeMap::new();
        let mut with = 0usize;
        let mut total = 0usize;
        for entry in walkdir(Path::new(&root)) {
            let name = entry.file_name().and_then(|s| s.to_str()).unwrap_or("");
            if !is_photo_or_video(name) {
                continue;
            }
            total += 1;
            if let Some((lat, lon)) = extract_coords(&entry) {
                with += 1;
                let place = place_for(lat, lon);
                let (key, label) = match &place {
                    Some(p) => (p.key.clone(), p.label.clone()),
                    None => ("none".to_string(), format!("{lat:.3},{lon:.3}")),
                };
                *seen.entry((key, label)).or_insert(0usize) += 1;
            }
        }
        for ((k, l), n) in &seen {
            println!("{n:3}  {k:16}  {l}");
        }
        println!("{with}/{total} media files have coordinates");
        assert!(total > 0);
    }

    fn walkdir(dir: &Path) -> Vec<PathBuf> {
        let mut out = Vec::new();
        if let Ok(rd) = std::fs::read_dir(dir) {
            for e in rd.flatten() {
                let p = e.path();
                if p.is_dir() {
                    out.extend(walkdir(&p));
                } else {
                    out.push(p);
                }
            }
        }
        out
    }

    #[test]
    fn geo_store_persists_last_wins_and_removes() {
        let d = tempfile::tempdir().unwrap();
        let mut st = GeoStore::open(d.path());
        assert!(!st.has("h1"));
        let place = GeoPlace {
            lat: 41.7,
            lon: 44.8,
            city: Some("Tbilisi".into()),
            country: Some("Georgia".into()),
            cc: Some("GE".into()),
            label: "Tbilisi, Georgia".into(),
            key: "georgia".into(),
        };
        st.set("h1", Some(place.clone())).unwrap();
        st.set("h2", None).unwrap();
        assert!(st.has("h2"));
        assert!(st.place("h2").is_none());
        drop(st);
        let reopened = GeoStore::open(d.path());
        assert_eq!(reopened.place("h1"), Some(&place));
        assert!(reopened.has("h2"));
        let mut st2 = reopened;
        assert_eq!(st2.remove_many(&["h1".to_string()]), 1);
        drop(st2);
        let again = GeoStore::open(d.path());
        assert!(!again.has("h1"));
        assert!(again.has("h2"));
    }
}
