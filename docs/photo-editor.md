# Photo editor & viewer

The photo viewer is also an editor. It is one shared script,
`assets/photo-editor.js`, served at `/photo-editor.js` and mounted by both the
phone page (`assets/index.html`) and the desktop app (`desktop/index.html`).

## Viewing

- The whole photo is drawn fit-to-stage at its true aspect ratio — never cropped
  or stretched; the image overlay fills the screen edge to edge (100dvh) with a
  small header and toolbar.
- **Delete**: the 🗑 button in the viewer header (phone) or Move to Bin in the
  footer (desktop) moves the shown file to the 30-day Bin and advances to the
  next one; each file row also has a 🗑 button. The row of the photo being
  viewed stays highlighted in the list behind the viewer.
- **Browse**: while viewing photos, swipe left/right on a phone (at fit size) or
  press ←/→ on a keyboard, or use the ‹ › header buttons, to move to the previous
  or next photo in the list; a position counter shows `2/12`.
- **Layout**: on phones the viewer header puts the file name and meta on one
  ellipsized line, with the action buttons (Faces, Bin, ‹ ›, Close) on a
  second row; the editor toolbar is two rows (zoom + fullscreen, then
  rotate/flip/crop/auto), and Edit/Reset sit above the save-size, Download
  and Save row. The empty footer collapses.
- **Zoom**: − / +, **Fit**, Ctrl/⌘ + mouse wheel, pinch on touch, double-click
  toggles 1× ↔ 2×. When zoomed past fit the photo scrolls — mouse wheel, drag,
  touch or scrollbars — to reach every part of it.
- **⛶ Fullscreen** toggles the Fullscreen API on the viewer overlay.
- **⟳ Rotate** 90°, **⇆ / ⇅ Flip** horizontal / vertical.
- **Faces**: face tagging is off by default. In the viewer header a **Faces**
  button appears for photos with detected faces (when the buffalo_l model is
  installed); it resets to off on every open. While on, a transparent box is
  drawn over each face (green with a name chip once labelled) and a row of
  face chips — 160 px crop + name field — appears under the photo. Type a name
  and press Enter (or blur) to tag the face; the same face in other photos is
  then recognized and labelled automatically. Tap a face box to focus its
  name field. Clearing the field removes the tag. Press **Faces** again to
  hide the boxes and chips without changing tags.

## Editing

Press **✎ Edit** to open the tool panel (it collapses so the photo gets full
height). Tabs:

| Tab | Controls |
|---|---|
| **Adjust** | Brightness, Contrast, Saturation, Warmth, Hue, Sharpen sliders |
| **Filters** | B&amp;W, Sepia, Invert, Vignette toggles + presets: Original, Vivid, Soft, Dramatic, Cool, Golden, Vintage, Noir, Fade, Polaroid, Cinematic |
| **Crop** | Draggable/resizable box with corner handles; aspect chips Free, 1:1, 4:3, 16:9, 3:4; Apply / Cancel |
| **Collage** | Combine several photos: Auto / 2 / 3 / 4 columns or Strip, Gap slider, background swatches, round corners, add/remove photos from the library |

Other buttons: **✨ Auto** (levels + gamma auto-enhance plus a gentle
contrast/saturation/sharpen lift) and **Reset all**.

Presets are plain combinations of the adjustment values (`PRESETS` in
`photo-editor.js`), so any preset can be fine-tuned afterwards with the sliders.

## Collage

- The photo you opened is always the first tile; **＋ Add photos** opens a
  picker of every photo in the library (tap to add/remove).
- Tiles are center-cropped to squares (`drawCover`) so the grid stays tidy;
  layout is `cols × rows` from the chosen column count or `Strip` (one row).
- All Adjust / Filters settings apply to the whole collage on export.
- Export builds the collage at up to 5000 px, then saves as a `_collage.jpg`
  copy in the same account.

## Saving at a target file size

The **Original size** dropdown next to **Save edited copy** offers
`Original size`, `20 KB`, `50 KB`, `100 KB`, `250 KB`, `500 KB`, `1 MB`,
`2 MB`, or `Custom…` (typed in KB).

When a target is chosen, `exportTarget()` writes a JPEG that is at most that
size while keeping the crop/rotation aspect ratio:

1. Try full resolution at quality 0.9. If it already fits, binary-search quality
   upward (up to 1.0, 3 probes) for the best quality under the budget.
2. Otherwise binary-search the scale (9 probes at quality 0.85) for the largest
   width/height that fits.
3. At that scale, binary-search quality between 0.5 and 0.95 (5 probes) to use
   the remaining budget.

The result reports its final size, pixel dimensions and quality in the small
estimate line (`Saved 18 KB · 260×303 · q85`), and saving shows the size in the
toast.

## Saving

- **Phone**: the edited blob is uploaded as a new file in the same account via
  `POST /api/upload` (`source=phone-edit`, name `<base>_edited.<ext>` or
  `<base>_collage.jpg`), so the original is untouched and SHA-256 dedupe applies.
- **Desktop**: the image is loaded as a blob URL (avoids canvas taint) and the
  edited blob is saved through the app's `save_file` IPC (`/api/admin/save`).
- With `Original size` the output is PNG when `keepPng` is set, otherwise JPEG
  q0.92. Crop or rotate does not change the format; filters are re-rendered at
  full export resolution.

## Verification notes

- Headless Chrome on the served origin: filters/presets update the state;
  `exportTarget(20 KB)` → 20,410 B at 260×303 (q85); `exportTarget(100 KB)` →
  98,852 B at 452×527 (q98); 2-photo collage exports at 1132×586 under 100 KB.
- Samsung Chrome: full photo fit at 360px with no overflow, crop 1:1 apply,
  preset preview, edited copy uploaded and listed.
- Desktop preview harness: real image opens in the new editor with 11 presets,
  Collage tab and save-size select.

> Related: [Viewers &amp; editing design](superpowers/specs/2026-12-31-viewers-editing-design.md) ·
> [Architecture](architecture/architecture.md) · [README](../README.md)
