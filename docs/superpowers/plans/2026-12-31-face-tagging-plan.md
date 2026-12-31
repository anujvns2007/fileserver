# Face tagging & recognition — implementation plan

Spec: [face-tagging-design.md](../specs/2026-12-31-face-tagging-design.md)

## Tasks (all delivered in `5adedc1`)

1. **Model manifest** (`src/search/models.rs`): add `faces` entry
   (`immich-app/buffalo_l`, pinned revision + sha256, detection/recognition
   files, InsightFace license) and `model_dir_name("faces") = "faces-buffalo-l"`.
2. **Face engine + store** (`src/search/faces.rs`): SCRFD detection, 5-point
   ArcFace alignment + 512-d embeddings, cosine matching, `FaceStore` over
   `faces.jsonl` / `people.json`, explicit-tag precedence; unit tests
   (cosine/store) + ignored model-gated buffalo_l test.
3. **Engine integration** (`src/search/mod.rs`): face store + lazy model slot,
   `index_faces_for` in `process()`, `backfill_faces` at startup and after
   model changes, `tag_face`/`faces_json`/`face_crop_jpeg`/`people_json`/
   `delete_person`, `face_labels_phrase` + person hits in `search()`, status
   `models.faces`; settings setters take `&Arc<Self>`.
4. **HTTP API** (`src/http_api.rs`): `/api/faces`, `/api/faces/tag`,
   `/api/faces/crop`, `/api/faces/people`, `/api/faces/people/{id}` under
   auth; integration test for 401 + missing model; model-count test → 5.
5. **Desktop IPC** (`src/bin/deskapp.rs`): `search_faces`, `search_faces_tag`.
6. **Viewers** (`assets/index.html`, `desktop/index.html`): overlay boxes,
   face chips with crop + name input, tap-box-focus, zoom-following redraw,
   toast, `clearFaces` on open/close; cache bust `?v=5`, SW `v6`.
7. **Docs**: README, CHANGELOG, HTTP API table, this spec/plan, AI search
   design, architecture/development maps, requirements progress.
8. **Verification**: `cargo test`, `cargo clippy --all-targets -- -D warnings`,
   `cargo fmt --check`; live tagging/recognition/search on lena + messi5;
   headless phone UI check; app rebuilt and relaunched.

## Rollback

Face records live only in `<dest>/search/faces.jsonl` and `people.json`;
deleting them (or the model folder) disables the feature without touching
photos or the search index.
