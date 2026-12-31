# Face tagging & recognition — design

Tag a face once (e.g. `Anuj` in photo 1) and the same face is then recognized
and labelled by that name in every other photo; typing the name in search
lists the photos that contain the person. Builds on the
[AI search design](2026-12-31-ai-search-design.md).

## Goals

- Detect faces in photos on-device (no cloud calls).
- Tag any detected face with a free-text name from the phone or desktop viewer.
- Label matching faces in other photos automatically as photos are indexed or
  the library is scanned.
- Search by person name; show face chips/crops and boxes in both viewers.
- Everything shared across accounts like the rest of the library.

## Non-goals

- Live camera recognition, face clustering of untagged faces, per-account
  private face lists, video frame face detection, HEIC photos (image crate).

## Model

InsightFace **buffalo_l** ONNX, downloaded on demand like the other search
models from Hugging Face `immich-app/buffalo_l` @
`d09715916a0778919a770c343533641e250b8699` into
`<models-dir>/faces-buffalo-l/`:

| File | HF path | Local | Size | SHA-256 |
|---|---|---|---|---|
| detection (SCRFD) | `detection/model.onnx` | `det.onnx` | 16.9 MB | `5838f7fe053675b1c7a08b633df49e7af5495cee0493c7dcf6697200b85b5b91` |
| recognition (ArcFace) | `recognition/model.onnx` | `rec.onnx` | 174.4 MB | `4c06341c33c2ca1f86781dab0e829f88ad5b64be9fba56e56bc9ebdefc619e43` |

License: **InsightFace non-commercial research license** (shown in the model
row; not bundled — user downloads it). Manifest id `faces`, label "Face
detection + recognition (buffalo_l)"; `MODELS` in `src/search/models.rs` has
five entries (`embed-gguf`, `embed`, `rerank`, `asr`, `faces`). ONNX Runtime is
pinned to CPU (`PreferCPU`) to avoid CoreML session-save issues.

## Detection & embedding (`src/search/faces.rs`)

- **Detect (SCRFD)**: 640×640 letterboxed (top-left, aspect-preserving) RGB
  `(x-127.5)/128`; per stride 8/16/32 (2 anchors/cell) read scores, box
  distances × stride existence, and 5 keypoint offsets × stride; score
  threshold 0.5, NMS IoU 0.4; sigmoid only if raw scores are not in [0,1].
  Boxes are mapped back to original image coordinates.
- **Embed (ArcFace)**: 112×112 crop aligned with a 5-point similarity
  transform to the InsightFace template (eyes, nose, mouth corners); input
  RGB `x/127.5 - 1`; output 512-d L2-normalized embedding, stored base64
  (f32 LE) in JSON records.
- **Match**: cosine similarity against each person's reference embeddings;
  best person above `MATCH_THRESHOLD = 0.40` wins. Tagging a face appends its
  embedding to that person's references; removing the tag removes it and drops
  the person when no references remain.

## Storage (`<dest>/search/`)

- `faces.jsonl` — append-only, last record per hash wins:
  `FaceRec { hash, model: "buffalo-l", faces: [{ bbox: [x0,y0,x1,y1], score, emb, tag: Option<String> }] }`.
  Rewritten atomically (+ fsync) when a tag changes. A record for a different
  model id is treated as missing and re-detected.
- `people.json` — `Person { id, name, embeds }[]` (references + count).
- **Label precedence**: an explicit `tag` wins (`tagged: true, recognized:
  false`); otherwise the best matching person labels the face (`label: name,
  recognized: true`); otherwise unlabelled.

## Engine integration (`src/search/mod.rs`)

- Slots `faces: Mutex<ModelSlot<FaceEngine>>` and
  `face_store: Mutex<FaceStore>`; `faces_ready()` / `ensure_faces()` lazy load.
- `index_faces_for(hash, path)` runs in the search worker for vision/indexed
  images during `process()`.
- `backfill_faces(self: &Arc<Self>)` spawns a thread at startup and after any
  model change (`after_model_change` also unloads the `faces` slot) scanning
  all visible images (jpg/jpeg/png/webp/bmp/tif/tiff/gif) that lack a
  buffalo-l face record.
- `tag_face(hash, index, name)` updates `faces.jsonl` + `people.json`;
  `faces_json(hash)` returns faces with `label`, `recognized`, `tagged` and
  bbox; `face_crop_jpeg(hash, index)` renders a 160 px JPEG thumbnail from the
  stored bbox.
- `people_json()` lists people with `refs`, `tagged`, `recognized` counts;
  `delete_person(id)` removes the person and clears its tags.
- `face_labels_phrase(hash)` feeds search: `search(query, filter, limit)`
  prepends person-name hits (tags + recognized, `search_person` honors the
  visible/device filters) with badges `face match` / `tagged face`, score
  `+1.0`, snippet `Face: <label>`; other results for a labelled photo get a
  `faces: Name1, Name2` badge.
- `status().models` adds `"faces": ready|downloading|missing|invalid`; the
  disabled (`--no-search`) fallback reports `"faces": "missing"`.

## HTTP API

All under the existing auth helper (`auth_slug` or loopback) — see
[http-api.md](../../architecture/http-api.md):

| Method | Path | Purpose |
|---|---|---|
| GET | `/api/faces?hash=` | faces of one photo with label/recognized/tagged + bbox |
| POST | `/api/faces/tag` | `{hash, index, name}` tag/rename; empty name clears |
| GET | `/api/faces/crop?hash=&index=` | 160 px JPEG face crop (`private, max-age=300`) |
| GET | `/api/faces/people` | people list with tagged/recognized counts |
| DELETE | `/api/faces/people/{id}` | delete a person and clear its tags |

Desktop IPC (`src/bin/deskapp.rs`): `search_faces` (GET `/api/faces?hash=`) and
`search_faces_tag` (POST `/api/faces/tag`); desktop preview mock returns empty.

## UI

Both viewers (phone `assets/index.html`, desktop `desktop/index.html`):

- Face tagging is off by default and resets to off on every photo open. A
  **Faces** toggle button (`#vFacesBtn`, `aria-pressed`) appears in the viewer
  header only when the photo has detected faces. `loadFaces(item)` fetches
  `/api/faces?hash=` and loads the natural image size; while the toggle is on
  it draws:
  - an overlay layer (`.pe-faces`) over the canvas with a box per face
    (`.pe-face`, green `.named` with a label chip); boxes follow zoom/pan
    (redrawn on the 500 ms tick using `lastFaceList`/`lastFaceNatural`);
  - a chip row (`.vfaces` / `.vface`) under the photo: 160 px crop
    (`/api/faces/crop`) + a name `<input>` prefilled with the label. Enter,
    blur or change calls `tagFace` (POST `/api/faces/tag`), shows a toast
    "Tagged as X — same face is now recognized in other photos", and
    refreshes the chips and overlay. Tapping a box focuses its chip input.
- `clearFaces()` on open/close; toggle off clears the boxes/chips without
  changing tags. Cache-busting: scripts `?v=5`, SW `VERSION=v7`.

## Verification

- Unit (`src/search/faces.rs`): `cosine_and_normalize_work`,
  `store_labels_explicit_tag_and_recognizes_known_face`; ignored model-gated
  `buffalo_l_detects_and_recognizes_sample_faces` (with
  `FILESERVER_TEST_FACES`, `FILESERVER_TEST_FACE_IMG`,
  `FILESERVER_TEST_FACE_IMG2`: lena 1 face, messi5 1 face, cross-person
  cosine 0.030, same-face resized crop 0.987).
- Integration (`tests/search_api.rs`): `faces_endpoints_require_auth_and_handle_missing_model`
  (401 without auth, missing-model states, disabled fallback).
- Live check: tagged "Anuj" on lena.jpg, resized lena_small.jpg auto-labelled
  `('Anuj', true)`, messi5.jpg `(None, false)`, `/api/search?q=Anuj` returned
  both with `face match` / `tagged face`, people list `{refs:1, tagged:1,
  recognized:1}`, crop 160 px JPEG; headless phone viewer showed the overlay
  box labelled "Name?", typing Anuj updated chip/box to `named`, next photo
  showed auto-recognized Anuj.

## Known limits

- Non-commercial research license for buffalo_l — not bundled; the user must
  accept/fetch it. Model folder ≈ 190 MB.
- Face embeddings are base64 f32 (512-d) per detected face in `faces.jsonl`;
  tens of thousands of faces grows it to tens of MB, fine for home libraries.
- Brute-force match against people references (in memory); fine for home scale.
- No clustering for unrecognized faces; video frames and HEIC are not scanned.
- Backfill runs sequentially on one thread after startup; large libraries take
  minutes (status shows faces model ready; records appear progressively).
