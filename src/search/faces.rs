//! Face detection (SCRFD) + recognition embeddings (ArcFace) — InsightFace buffalo_l ONNX.
//!
//! Models (`<models-dir>/faces-buffalo-l/`):
//!   det.onnx  SCRFD 640x640: input [1,3,640,640] RGB (x-127.5)/128 -> per stride 8/16/32:
//!             scores (n,1), bbox distances (n,4) *stride, 5 kps distances (n,10) *stride
//!   rec.onnx  ArcFace 112x112: input [1,3,112,112] RGB (x/127.5 - 1) -> 512-d embedding
//!
//! Faces are stored per image hash in `<dest>/search/faces.jsonl`; named people live in
//! `<dest>/search/people.json` with their reference embeddings. A face gets its name
//! from an explicit tag, or from the nearest known person within `MATCH_THRESHOLD`.

use super::Fail;
use base64::Engine;
use image::{DynamicImage, GenericImageView, RgbImage};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

pub const FACE_MODEL_ID: &str = "buffalo-l";
pub const FACE_DIM: usize = 512;
/// Cosine similarity threshold for recognizing a known person (insightface ~0.4).
pub const MATCH_THRESHOLD: f32 = 0.40;

const DET_SIZE: usize = 640;
const DET_STRIDES: [usize; 3] = [8, 16, 32];
const DET_THRESHOLD: f32 = 0.5;
const NMS_THRESHOLD: f32 = 0.4;
const NUM_ANCHORS: usize = 2;

/// ArcFace 5-point template on the 112x112 aligned crop (left eye, right eye, nose,
/// left mouth, right mouth).
const ARC_TEMPLATE: [[f32; 2]; 5] = [
    [38.2946, 51.6963],
    [73.5318, 51.5014],
    [56.0252, 71.7366],
    [41.5493, 92.3655],
    [70.7299, 92.2041],
];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Face {
    /// [x1, y1, x2, y2] in original image pixels.
    pub bbox: [f32; 4],
    pub score: f32,
    #[serde(with = "emb_b64")]
    pub emb: Vec<f32>,
    /// Explicit name given by the user (wins over recognition).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tag: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FaceRec {
    pub hash: String,
    pub model: String,
    pub faces: Vec<Face>,
}

mod emb_b64 {
    use super::*;
    pub fn serialize<S: serde::Serializer>(v: &Vec<f32>, s: S) -> Result<S::Ok, S::Error> {
        let mut bytes = Vec::with_capacity(v.len() * 4);
        for x in v {
            bytes.extend_from_slice(&x.to_le_bytes());
        }
        s.serialize_str(&base64::engine::general_purpose::STANDARD.encode(bytes))
    }
    pub fn deserialize<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<f32>, D::Error> {
        let s = String::deserialize(d)?;
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(s.as_bytes())
            .map_err(serde::de::Error::custom)?;
        Ok(bytes
            .as_chunks::<4>()
            .0
            .iter()
            .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
            .collect())
    }
}

/// A named person: reference embeddings from every face tagged with this name.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Person {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub embeds: Vec<Vec<f32>>,
}

/// One detector candidate: bbox, confidence, 5 keypoints.
type DetCand = ([f32; 4], f32, [[f32; 2]; 5]);

/// One detected + embedded face (before storage).
#[derive(Debug, Clone)]
pub struct RawFace {
    pub bbox: [f32; 4],
    pub score: f32,
    pub emb: Vec<f32>,
}

pub struct FaceEngine {
    det: Mutex<ort::session::Session>,
    rec: Mutex<ort::session::Session>,
}

fn build_session(
    env: &ort::environment::Environment,
    path: &Path,
) -> Result<ort::session::Session, Fail> {
    if !path.exists() {
        return Err(Fail::MissingModel("faces"));
    }
    let intra = std::thread::available_parallelism()
        .map(|n| n.get().saturating_sub(1))
        .unwrap_or(1)
        .clamp(1, 4);
    ort::session::Session::builder(env)
        .map_err(|e| Fail::Decode(e.to_string()))?
        .with_auto_device(ort::session::builder::AutoDevicePolicy::PreferCPU)
        .map_err(|e| Fail::Decode(e.to_string()))?
        .with_intra_threads(intra)
        .map_err(|e| Fail::Decode(e.to_string()))?
        .commit_from_file(path)
        .map_err(|e| Fail::Decode(format!("face model {}: {e}", path.display())))
}

impl FaceEngine {
    pub fn load(dir: &Path) -> Result<Self, Fail> {
        let env = super::ort_env()?;
        let det = build_session(env, &dir.join("det.onnx"))?;
        let rec = build_session(env, &dir.join("rec.onnx"))?;
        Ok(FaceEngine {
            det: Mutex::new(det),
            rec: Mutex::new(rec),
        })
    }

    /// Detect and embed faces in `path`. Returns an empty list for images with no faces.
    pub fn detect_and_embed(&self, path: &Path) -> Result<Vec<RawFace>, Fail> {
        let (rgba, orientation) = crate::media::decode_image(path)
            .map_err(|e| Fail::Decode(format!("image open: {e}")))?;
        let mut img = image::DynamicImage::ImageRgba8(rgba);
        img.apply_orientation(orientation);
        self.detect_and_embed_img(&img)
    }

    pub fn detect_and_embed_img(&self, img: &DynamicImage) -> Result<Vec<RawFace>, Fail> {
        let cands = self.detect(img)?;
        let mut out = Vec::with_capacity(cands.len());
        for (bbox, score, kps) in cands {
            if let Ok(emb) = self.embed(img, &kps) {
                out.push(RawFace { bbox, score, emb });
            }
        }
        Ok(out)
    }

    fn detect(&self, img: &DynamicImage) -> Result<Vec<DetCand>, Fail> {
        let (w0, h0) = img.dimensions();
        // Fit inside 640x640 keeping aspect ratio, top-left aligned (SCRFD convention).
        let scale = (DET_SIZE as f32 / w0 as f32).min(DET_SIZE as f32 / h0 as f32);
        let nw = ((w0 as f32 * scale).round() as u32).max(1);
        let nh = ((h0 as f32 * scale).round() as u32).max(1);
        let resized = img
            .resize_exact(nw, nh, image::imageops::FilterType::Triangle)
            .to_rgb8();
        let mut input = vec![0f32; 3 * DET_SIZE * DET_SIZE];
        for y in 0..nh as usize {
            for x in 0..nw as usize {
                let p = resized.get_pixel(x as u32, y as u32);
                for c in 0..3 {
                    input[c * DET_SIZE * DET_SIZE + y * DET_SIZE + x] =
                        (p.0[c] as f32 - 127.5) / 128.0;
                }
            }
        }
        let tensor = ort::value::Tensor::from_array((
            vec![1i64, 3, DET_SIZE as i64, DET_SIZE as i64],
            input,
        ))
        .map_err(|e| Fail::Decode(e.to_string()))?;
        let mut sess = self.det.lock().unwrap_or_else(|p| p.into_inner());
        let input_name = sess.inputs()[0].name().to_string();
        let outputs = sess
            .run(ort::inputs![input_name.as_str() => tensor])
            .map_err(|e| Fail::Decode(format!("face detect: {e}")))?;
        // Classify outputs by shape: last dim 1 = scores, 4 = bbox, 10 = kps; rows = anchors.
        let mut scores: HashMap<usize, Vec<f32>> = HashMap::new();
        let mut bboxes: HashMap<usize, Vec<f32>> = HashMap::new();
        let mut kpss: HashMap<usize, Vec<f32>> = HashMap::new();
        for (_, val) in outputs.iter() {
            let Ok(arr) = val.try_extract_tensor::<f32>() else {
                continue;
            };
            let shape: Vec<usize> = arr.0.iter().map(|&x| x as usize).collect();
            let rows = shape.first().copied().unwrap_or(0);
            let cols = if shape.len() > 1 { shape[1] } else { 1 };
            let stride = DET_STRIDES.iter().copied().find(|s| {
                let n = (DET_SIZE / s) * (DET_SIZE / s) * NUM_ANCHORS;
                n == rows
            });
            let Some(stride) = stride else { continue };
            let data = arr.1.to_vec();
            match cols {
                1 => {
                    scores.insert(stride, data);
                }
                4 => {
                    bboxes.insert(stride, data);
                }
                10 => {
                    kpss.insert(stride, data);
                }
                _ => {}
            };
        }
        let mut cands: Vec<DetCand> = Vec::new();
        for stride in DET_STRIDES {
            let (Some(sc), Some(bb), Some(kp)) =
                (scores.get(&stride), bboxes.get(&stride), kpss.get(&stride))
            else {
                continue;
            };
            // Scores may be raw logits or already sigmoid-activated by the export.
            let max_raw = sc.iter().copied().fold(f32::MIN, f32::max);
            let apply_sigmoid = max_raw > 1.0 || max_raw < 0.0;
            let fh = DET_SIZE / stride;
            let fw = DET_SIZE / stride;
            for i in 0..fh {
                for j in 0..fw {
                    for k in 0..NUM_ANCHORS {
                        let idx = (i * fw + j) * NUM_ANCHORS + k;
                        if idx >= sc.len() {
                            continue;
                        }
                        let raw = sc[idx];
                        let s = if apply_sigmoid {
                            1.0 / (1.0 + (-raw).exp())
                        } else {
                            raw
                        };
                        if s < DET_THRESHOLD {
                            continue;
                        }
                        let cx = (j as f32) * stride as f32;
                        let cy = (i as f32) * stride as f32;
                        let d = &bb[idx * 4..idx * 4 + 4];
                        let st = stride as f32;
                        let bbox = [
                            (cx - d[0] * st) / scale,
                            (cy - d[1] * st) / scale,
                            (cx + d[2] * st) / scale,
                            (cy + d[3] * st) / scale,
                        ];
                        let mut pts = [[0f32; 2]; 5];
                        for (m, p) in pts.iter_mut().enumerate() {
                            let kx = kp[idx * 10 + m * 2];
                            let ky = kp[idx * 10 + m * 2 + 1];
                            p[0] = (cx + kx * st) / scale;
                            p[1] = (cy + ky * st) / scale;
                        }
                        cands.push((bbox, s, pts));
                    }
                }
            }
        }
        // NMS by score.
        cands.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
        let mut keep: Vec<DetCand> = Vec::new();
        for c in cands {
            if keep.iter().any(|k| iou(k.0, c.0) > NMS_THRESHOLD) {
                continue;
            }
            keep.push(c);
        }
        Ok(keep)
    }

    /// Align a face by its 5 keypoints to 112x112 and embed it (L2-normalized 512-d).
    pub fn embed(&self, img: &DynamicImage, kps: &[[f32; 2]; 5]) -> Result<Vec<f32>, Fail> {
        let crop = align_face(img, kps);
        let mut input = vec![0f32; 3 * 112 * 112];
        for y in 0..112usize {
            for x in 0..112usize {
                let p = crop.get_pixel(x as u32, y as u32);
                for c in 0..3 {
                    input[c * 112 * 112 + y * 112 + x] = p.0[c] as f32 / 127.5 - 1.0;
                }
            }
        }
        let tensor = ort::value::Tensor::from_array((vec![1i64, 3, 112, 112], input))
            .map_err(|e| Fail::Decode(e.to_string()))?;
        let mut sess = self.rec.lock().unwrap_or_else(|p| p.into_inner());
        let input_name = sess.inputs()[0].name().to_string();
        let outputs = sess
            .run(ort::inputs![input_name.as_str() => tensor])
            .map_err(|e| Fail::Decode(format!("face embed: {e}")))?;
        let (_, val) = outputs
            .iter()
            .next()
            .ok_or_else(|| Fail::Decode("face embed: no output".into()))?;
        let (_, data) = val
            .try_extract_tensor::<f32>()
            .map_err(|e| Fail::Decode(e.to_string()))?;
        let mut v: Vec<f32> = data.iter().take(FACE_DIM).copied().collect();
        normalize(&mut v);
        Ok(v)
    }
}

pub fn normalize(v: &mut [f32]) {
    let n = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    if n > 0.0 {
        for x in v.iter_mut() {
            *x /= n;
        }
    }
}

pub fn cosine(a: &[f32], b: &[f32]) -> f32 {
    if a.len() != b.len() || a.is_empty() {
        return 0.0;
    }
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}

fn iou(a: [f32; 4], b: [f32; 4]) -> f32 {
    let x1 = a[0].max(b[0]);
    let y1 = a[1].max(b[1]);
    let x2 = a[2].min(b[2]);
    let y2 = a[3].min(b[3]);
    let inter = (x2 - x1).max(0.0) * (y2 - y1).max(0.0);
    let area = |r: [f32; 4]| (r[2] - r[0]).max(0.0) * (r[3] - r[1]).max(0.0);
    let union = area(a) + area(b) - inter;
    if union > 0.0 {
        inter / union
    } else {
        0.0
    }
}

/// Similarity-transform the image so the 5 keypoints land on the ArcFace template,
/// then bilinear-sample a 112x112 RGB crop.
fn align_face(img: &DynamicImage, kps: &[[f32; 2]; 5]) -> RgbImage {
    let src = &img.to_rgb8();
    let (sw, sh) = (src.width() as f32, src.height() as f32);
    let n = 5.0f32;
    let (mut sx, mut sy, mut dx, mut dy) = (0f32, 0f32, 0f32, 0f32);
    for i in 0..5 {
        sx += kps[i][0];
        sy += kps[i][1];
        dx += ARC_TEMPLATE[i][0];
        dy += ARC_TEMPLATE[i][1];
    }
    sx /= n;
    sy /= n;
    dx /= n;
    dy /= n;
    let (mut num_a, mut num_b, mut den) = (0f32, 0f32, 0f32);
    for i in 0..5 {
        let px = kps[i][0] - sx;
        let py = kps[i][1] - sy;
        let qx = ARC_TEMPLATE[i][0] - dx;
        let qy = ARC_TEMPLATE[i][1] - dy;
        num_a += qx * px + qy * py;
        num_b += qy * px - qx * py;
        den += px * px + py * py;
    }
    let (a, b) = if den > 0.0 {
        (num_a / den, num_b / den)
    } else {
        (1.0, 0.0)
    };
    let tx = dx - (a * sx - b * sy);
    let ty = dy - (b * sx + a * sy);
    // Inverse: src = A^-1 (dst - t), A = [[a,-b],[b,a]].
    let det = (a * a + b * b).max(1e-6);
    let mut out = RgbImage::new(112, 112);
    for v in 0..112u32 {
        for u in 0..112u32 {
            let ox = u as f32 - tx;
            let oy = v as f32 - ty;
            let px = (a * ox + b * oy) / det;
            let py = (-b * ox + a * oy) / det;
            let p = sample_bilinear(src, sw, sh, px, py);
            out.put_pixel(u, v, p);
        }
    }
    out
}

fn sample_bilinear(src: &RgbImage, w: f32, h: f32, x: f32, y: f32) -> image::Rgb<u8> {
    if x < -1.0 || y < -1.0 || x > w || y > h {
        return image::Rgb([0, 0, 0]);
    }
    let x = x.clamp(0.0, w - 1.0);
    let y = y.clamp(0.0, h - 1.0);
    let x0 = x.floor() as u32;
    let y0 = y.floor() as u32;
    let x1 = (x0 + 1).min(src.width() - 1);
    let y1 = (y0 + 1).min(src.height() - 1);
    let fx = x - x0 as f32;
    let fy = y - y0 as f32;
    let p00 = src.get_pixel(x0, y0);
    let p10 = src.get_pixel(x1, y0);
    let p01 = src.get_pixel(x0, y1);
    let p11 = src.get_pixel(x1, y1);
    let mut out = [0u8; 3];
    for c in 0..3 {
        let top = p00.0[c] as f32 * (1.0 - fx) + p10.0[c] as f32 * fx;
        let bot = p01.0[c] as f32 * (1.0 - fx) + p11.0[c] as f32 * fx;
        out[c] = (top * (1.0 - fy) + bot * fy).round().clamp(0.0, 255.0) as u8;
    }
    image::Rgb(out)
}

/// Crop one face with padding (for face chips / previews), resized to ~160 px.
pub fn face_crop(img: &DynamicImage, bbox: [f32; 4], size: u32) -> image::RgbImage {
    let (w, h) = img.dimensions();
    let bw = (bbox[2] - bbox[0]).max(1.0);
    let bh = (bbox[3] - bbox[1]).max(1.0);
    let side = bw.max(bh) * 1.35;
    let cx = (bbox[0] + bbox[2]) / 2.0;
    let cy = (bbox[1] + bbox[3]) / 2.0;
    let x1 = (cx - side / 2.0).clamp(0.0, w as f32);
    let y1 = (cy - side / 2.0).clamp(0.0, h as f32);
    let x2 = (cx + side / 2.0).clamp(0.0, w as f32);
    let y2 = (cy + side / 2.0).clamp(0.0, h as f32);
    let cw = (x2 - x1).max(1.0) as u32;
    let ch = (y2 - y1).max(1.0) as u32;
    img.crop_imm(x1 as u32, y1 as u32, cw, ch)
        .resize_exact(size, size, image::imageops::FilterType::Triangle)
        .to_rgb8()
}

// ---------------------------------------------------------------------------
// Persistence: faces per hash + named people
// ---------------------------------------------------------------------------

/// Face storage and people registry under `<dest>/search/`.
pub struct FaceStore {
    faces_path: PathBuf,
    people_path: PathBuf,
    faces: HashMap<String, FaceRec>,
    people: Vec<Person>,
}

impl FaceStore {
    pub fn open(dest: &Path) -> Self {
        let dir = dest.join("search");
        let faces_path = dir.join("faces.jsonl");
        let people_path = dir.join("people.json");
        let mut faces = HashMap::new();
        if let Ok(text) = std::fs::read_to_string(&faces_path) {
            for line in text.lines() {
                if let Ok(rec) = serde_json::from_str::<FaceRec>(line) {
                    faces.insert(rec.hash.clone(), rec);
                }
            }
        }
        let people: Vec<Person> = std::fs::read_to_string(&people_path)
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default();
        FaceStore {
            faces_path,
            people_path,
            faces,
            people,
        }
    }

    pub fn get(&self, hash: &str) -> Option<&FaceRec> {
        self.faces.get(hash)
    }

    pub fn has_faces(&self, hash: &str, model: &str) -> bool {
        self.faces
            .get(hash)
            .map(|r| r.model == model)
            .unwrap_or(false)
    }

    pub fn faces_for_model(&self, model: &str) -> Vec<&FaceRec> {
        self.faces.values().filter(|r| r.model == model).collect()
    }

    /// Replace the stored faces for one hash (appends last-wins + fsync).
    pub fn set_faces(&mut self, hash: &str, model: &str, raw: Vec<RawFace>) -> std::io::Result<()> {
        let rec = FaceRec {
            hash: hash.to_string(),
            model: model.to_string(),
            faces: raw
                .into_iter()
                .map(|f| Face {
                    bbox: f.bbox,
                    score: f.score,
                    emb: f.emb,
                    tag: None,
                })
                .collect(),
        };
        if let Some(dir) = self.faces_path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let line = serde_json::to_string(&rec).map_err(std::io::Error::other)?;
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.faces_path)?;
        writeln!(f, "{line}")?;
        f.sync_all()?;
        self.faces.insert(hash.to_string(), rec);
        Ok(())
    }

    pub fn people(&self) -> &[Person] {
        &self.people
    }

    fn save_people(&self) -> std::io::Result<()> {
        if let Some(dir) = self.people_path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = self.people_path.with_extension("json.tmp");
        {
            use std::io::Write;
            let mut f = std::fs::File::create(&tmp)?;
            f.write_all(
                serde_json::to_string(&self.people)
                    .map_err(std::io::Error::other)?
                    .as_bytes(),
            )?;
            f.sync_all()?;
        }
        std::fs::rename(&tmp, &self.people_path)?;
        Ok(())
    }

    /// Label of a face: explicit tag, else login name of the nearest person above the
    /// match threshold. Returns (label, recognized).
    pub fn label_for(&self, face: &Face) -> Option<(String, bool)> {
        if let Some(t) = face.tag.as_deref().map(str::trim).filter(|t| !t.is_empty()) {
            return Some((t.to_string(), false));
        }
        let mut best: Option<(f32, &str)> = None;
        for p in &self.people {
            for e in &p.embeds {
                let c = cosine(&face.emb, e);
                if c >= MATCH_THRESHOLD && best.map(|(bc, _)| c > bc).unwrap_or(true) {
                    best = Some((c, p.name.as_str()));
                }
            }
        }
        best.map(|(_, n)| (n.to_string(), true))
    }

    /// Tag face `idx` of `hash` with `name` (empty clears the tag). Tagging adds the
    /// face embedding to that person; clearing removes it.
    pub fn tag_face(&mut self, hash: &str, idx: usize, name: &str) -> Result<(), String> {
        let name = name.trim();
        let face_rec = self
            .faces
            .get_mut(hash)
            .ok_or_else(|| "no faces for this photo".to_string())?;
        if idx >= face_rec.faces.len() {
            return Err("face index out of range".into());
        }
        let old = face_rec.faces[idx].tag.clone();
        if name.is_empty() {
            face_rec.faces[idx].tag = None;
        } else {
            face_rec.faces[idx].tag = Some(name.to_string());
        }
        let emb = face_rec.faces[idx].emb.clone();
        // Update people registry: remove the old tag's reference when it changes.
        if let Some(oldn) = old.as_deref() {
            if oldn != name || name.is_empty() {
                self.remove_ref_from_person(oldn, hash, idx, &emb);
            }
        }
        if !name.is_empty() && old.as_deref() != Some(name) {
            self.add_ref_to_person(name, hash, idx, emb);
        }
        self.rewrite_faces()?;
        self.save_people().map_err(|e| e.to_string())?;
        Ok(())
    }

    fn add_ref_to_person(&mut self, name: &str, hash: &str, idx: usize, emb: Vec<f32>) {
        let person = match self
            .people
            .iter_mut()
            .find(|p| p.name.eq_ignore_ascii_case(name))
        {
            Some(p) => p,
            None => {
                self.people.push(Person {
                    id: format!("p_{}", uuid::Uuid::new_v4().simple()),
                    name: name.to_string(),
                    embeds: Vec::new(),
                });
                self.people.last_mut().unwrap()
            }
        };
        let _ = (hash, idx);
        // Skip duplicate embeddings (same tag applied twice).
        if !person.embeds.iter().any(|e| cosine(e, &emb) > 0.999) {
            person.embeds.push(emb);
        }
    }

    fn remove_ref_from_person(&mut self, name: &str, _hash: &str, _idx: usize, emb: &[f32]) {
        if let Some(p) = self
            .people
            .iter_mut()
            .find(|p| p.name.eq_ignore_ascii_case(name))
        {
            // Remove the matching embedding (within float noise of the exact same face).
            if let Some(pos) = p.embeds.iter().position(|e| cosine(e, emb) > 0.999) {
                p.embeds.remove(pos);
            }
        }
        // Drop people that have no remaining tagged faces.
        self.people.retain(|p| !p.embeds.is_empty());
    }

    /// Remove a named person: clears its tag on every face and drops its references.
    pub fn delete_person(&mut self, id: &str) -> Result<bool, String> {
        let Some(name) = self
            .people
            .iter()
            .find(|p| p.id == id)
            .map(|p| p.name.clone())
        else {
            return Ok(false);
        };
        self.people.retain(|p| p.id != id);
        for rec in self.faces.values_mut() {
            for f in rec.faces.iter_mut() {
                if f.tag
                    .as_deref()
                    .map(|t| t.eq_ignore_ascii_case(&name))
                    .unwrap_or(false)
                {
                    f.tag = None;
                }
            }
        }
        self.rewrite_faces()?;
        self.save_people().map_err(|e| e.to_string())?;
        Ok(true)
    }

    /// Drop every stored face (with its embeddings) for one image hash and remove
    /// the hash's faces from the named people's reference embeddings.
    pub fn remove_hash(&mut self, hash: &str) -> Result<bool, String> {
        let Some(rec) = self.faces.remove(hash) else {
            return Ok(false);
        };
        // Untagging is what keeps people.json from keeping reference embeddings of
        // a face the user deleted.
        let mut people_changed = false;
        for f in &rec.faces {
            if let Some(tag) = f.tag.as_deref() {
                if let Some(p) = self
                    .people
                    .iter_mut()
                    .find(|p| p.name.eq_ignore_ascii_case(tag))
                {
                    if let Some(pos) = p.embeds.iter().position(|e| cosine(e, &f.emb) > 0.999) {
                        p.embeds.remove(pos);
                        people_changed = true;
                    }
                }
            }
        }
        let before = self.people.len();
        self.people.retain(|p| !p.embeds.is_empty());
        if before != self.people.len() {
            people_changed = true;
        }
        self.rewrite_faces()?;
        if people_changed {
            self.save_people().map_err(|e| e.to_string())?;
        }
        Ok(true)
    }

    fn rewrite_faces(&self) -> Result<(), String> {
        use std::io::Write;
        if let Some(dir) = self.faces_path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let mut out = String::new();
        for rec in self.faces.values() {
            if let Ok(line) = serde_json::to_string(rec) {
                out.push_str(&line);
                out.push('\n');
            }
        }
        let tmp = self.faces_path.with_extension("jsonl.tmp");
        let mut f = std::fs::File::create(&tmp).map_err(|e| e.to_string())?;
        f.write_all(out.as_bytes()).map_err(|e| e.to_string())?;
        f.sync_all().map_err(|e| e.to_string())?;
        std::fs::rename(&tmp, &self.faces_path).map_err(|e| e.to_string())?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unit(v: Vec<f32>) -> Vec<f32> {
        let mut v = v;
        normalize(&mut v);
        v
    }

    #[test]
    fn cosine_and_normalize_work() {
        let a = unit(vec![3.0, 4.0]);
        assert!((a[0] - 0.6).abs() < 1e-5 && (a[1] - 0.8).abs() < 1e-5);
        assert!((cosine(&a, &a) - 1.0).abs() < 1e-5);
        assert_eq!(cosine(&[1.0], &[1.0, 2.0]), 0.0);
    }

    #[test]
    fn store_labels_explicit_tag_and_recognizes_known_face() {
        let d = tempfile::tempdir().unwrap();
        let mut st = FaceStore::open(d.path());
        let e1 = unit(vec![1.0, 0.0, 0.0, 0.0]);
        let e2 = unit(vec![0.98, 0.19, 0.0, 0.0]); // close to e1 (cos ~0.98)
        let e3 = unit(vec![0.0, 1.0, 0.0, 0.0]); // different person
        st.set_faces(
            "h1",
            FACE_MODEL_ID,
            vec![RawFace {
                bbox: [0.0, 0.0, 10.0, 10.0],
                score: 0.9,
                emb: e1.clone(),
            }],
        )
        .unwrap();
        st.set_faces(
            "h2",
            FACE_MODEL_ID,
            vec![RawFace {
                bbox: [0.0, 0.0, 10.0, 10.0],
                score: 0.9,
                emb: e2.clone(),
            }],
        )
        .unwrap();
        st.set_faces(
            "h3",
            FACE_MODEL_ID,
            vec![RawFace {
                bbox: [0.0, 0.0, 10.0, 10.0],
                score: 0.9,
                emb: e3.clone(),
            }],
        )
        .unwrap();
        // Unknown before any tag.
        let f1 = st.get("h1").unwrap().faces[0].clone();
        assert_eq!(st.label_for(&f1), None);
        // Tag h1 face 0 as Anuj -> becomes a known person.
        st.tag_face("h1", 0, "Anuj").unwrap();
        assert_eq!(st.people().len(), 1);
        assert_eq!(st.people()[0].name, "Anuj");
        // h1 shows the explicit tag; h2 (same face) is recognized; h3 is not.
        let f1 = st.get("h1").unwrap().faces[0].clone();
        let f2 = st.get("h2").unwrap().faces[0].clone();
        let f3 = st.get("h3").unwrap().faces[0].clone();
        assert_eq!(st.label_for(&f1), Some(("Anuj".into(), false)));
        assert_eq!(st.label_for(&f2), Some(("Anuj".into(), true)));
        assert_eq!(st.label_for(&f3), None);
        // Persisted across reopen.
        let st2 = FaceStore::open(d.path());
        let f2b = st2.get("h2").unwrap().faces[0].clone();
        assert_eq!(st2.label_for(&f2b), Some(("Anuj".into(), true)));
        assert_eq!(st2.people().len(), 1);
        // Clearing the tag drops the empty person; h2 no longer recognized.
        let mut st3 = FaceStore::open(d.path());
        st3.tag_face("h1", 0, "").unwrap();
        assert!(st3.people().is_empty());
        let f2c = st3.get("h2").unwrap().faces[0].clone();
        assert_eq!(st3.label_for(&f2c), None);
    }

    #[test]
    fn remove_hash_drops_faces_and_person_references() {
        let d = tempfile::tempdir().unwrap();
        let mut st = FaceStore::open(d.path());
        let e1 = unit(vec![1.0, 0.0, 0.0, 0.0]);
        st.set_faces(
            "h1",
            FACE_MODEL_ID,
            vec![RawFace {
                bbox: [0.0, 0.0, 10.0, 10.0],
                score: 0.9,
                emb: e1.clone(),
            }],
        )
        .unwrap();
        st.tag_face("h1", 0, "Anuj").unwrap();
        assert_eq!(st.people().len(), 1);
        assert!(st.remove_hash("h1").unwrap());
        assert!(st.get("h1").is_none());
        assert!(
            st.people().is_empty(),
            "reference embedding must go with the face"
        );
        assert!(!st.remove_hash("h1").unwrap());
        // Persisted: reopened store has neither the faces nor the person.
        let st2 = FaceStore::open(d.path());
        assert!(st2.get("h1").is_none());
        assert!(st2.people().is_empty());
    }

    #[test]
    #[ignore]
    fn buffalo_l_detects_and_recognizes_sample_faces() {
        let dir = std::env::var("FILESERVER_TEST_FACES").expect("FILESERVER_TEST_FACES");
        let img_path = std::env::var("FILESERVER_TEST_FACE_IMG").expect("FILESERVER_TEST_FACE_IMG");
        let other = std::env::var("FILESERVER_TEST_FACE_IMG2").expect("FILESERVER_TEST_FACE_IMG2");
        let eng = FaceEngine::load(Path::new(&dir)).unwrap();
        let a = eng.detect_and_embed(Path::new(&img_path)).unwrap();
        assert!(!a.is_empty(), "no face in {img_path}");
        let b = eng.detect_and_embed(Path::new(&other)).unwrap();
        assert!(!b.is_empty(), "no face in {other}");
        let same_face_self = cosine(&a[0].emb, &a[0].emb);
        assert!(same_face_self > 0.99);
        eprintln!(
            "faces a={} b={} cross={:.3}",
            a.len(),
            b.len(),
            cosine(&a[0].emb, &b[0].emb)
        );
        assert!(
            cosine(&a[0].emb, &b[0].emb) < MATCH_THRESHOLD,
            "different people must not match"
        );
        // Same face in a re-encoded/cropped copy must match above threshold.
        let img = image::open(Path::new(&img_path)).unwrap();
        let crop = face_crop(&img, a[0].bbox, 300);
        let (w, h) = (crop.width(), crop.height());
        let canvas = image::DynamicImage::ImageRgb8(crop).resize_exact(
            w,
            h,
            image::imageops::FilterType::Triangle,
        );
        let b2 = eng.detect_and_embed_img(&canvas).unwrap();
        assert_eq!(b2.len(), 1, "cropped face must be detected once");
        let sim = cosine(&a[0].emb, &b2[0].emb);
        eprintln!("same-face similarity = {sim:.3}");
        assert!(sim > MATCH_THRESHOLD, "same face must match: {sim}");
    }
}
