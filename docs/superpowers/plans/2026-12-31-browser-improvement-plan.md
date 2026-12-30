# Mobile Browser Page Improvement Plan

Date: 2026-12-31
Scope: `assets/index.html` (phone browser page served at `/`) and small additive changes in `src/http_api.rs` / `src/store.rs` for bulk bin, pagination, and upload status.
Related: `PRODUCT.md`, `DESIGN.md`, `docs/superpowers/specs/2026-12-30-rust-fileserver-design.md`, `docs/superpowers/specs/2026-12-31-viewers-editing-design.md`.
Evidence: `.impeccable/review/sync-phone-presync.png`, `sync-phone-midsync.png`, `sync-phone-postsync.png`, `.impeccable/surface-briefs/home.md`.

This is a plan, not code. No build step: the page is one inline HTML file. Every task below must keep it working with no JS framework and no new dependency.

**Line numbers:** CSS/markup/JS numbers `p.` refer to the committed `HEAD` version (`git show HEAD:assets/index.html`, 1400 lines), which matches the screenshots above. Numbers marked `wc` refer to the uncommitted working-copy edits already on disk (1419 lines: `.uploadcard`, `.scrolly`, `.grow`, `.iconbtn`, and the overflow fix). The working copy is close to Task 2-3, but it is a partial solution: see 1.2 item 4.

---

## 1. Current state and concrete problems

### 1.1 What is on the page

One HTML file, one IIFE. Two screens: `#login` (p.220-240) and `#app` (p.242-303). In `#app`, top to bottom:

- Header: title, `#devName`, `#transportBadge` (p.243-246).
- Section "This device" + 4 stat tiles `#statGrid` `Photos / Videos / Docs / Other` (p.248-254). They are not buttons and have no click handler; the tiles only highlight when the `Only show` filter matches (p.659-661).
- Section "Sources" + 7 source chips `#sourceChips` (p.256-257; labels p.326-334) + 2 action buttons `+ Add folder…` and `Clear` (p.258-261).
- Section "Only show" + 5 type chips `#typeFilters` (p.263-264; `TYPE_FILTERS` p.335-341).
- Progress panel: bar, 3 stats, current file, per-file queue, `Activity log` (p.266-279).
- `Start sync` (p.281) and hidden `Pause` (p.282).
- Files panel: segmented `Files / Duplicates / Bin` + `Refresh` (p.284-291), two horizontally scrolling chip rows `#mKindFilters` (4 chips) and `#mUserFilters` (1 + N users) (p.293-294), and the list `#files` (p.295).
- Footer with destination path and `Switch device` (p.298-302). The footer is dim grey and `Switch device` is below the fold.
- Viewer overlay `#vOverlay` (p.306-312): fixed box, 88vh, white chrome around dark media.
- Toast `#toast` (p.313).

Server endpoints the page uses or can use (`src/http_api.rs:114-138`): `/api/health`, `/api/login`, `/api/register`, `/api/upload` (multipart), `/api/files?all=1`, `/api/received`, `/api/download/{name}?device=&inline=1` (Range/206 supported, lines 443-490), `/api/duplicates`, `/api/bin` (X-Device filter), `/api/bin/{id}/restore`, `DELETE /api/bin/{id}`, `/api/bin/{id}/preview`, `DELETE /api/files/{name}` (loopback only, line 727), gRPC-Web `fs.Files/UploadChunk`, `CancelUpload` (line 1036), `ListFiles`.

### 1.2 Overflow at 390px (the viewport grows to ~516px)

`body` has `overflow-x: hidden` (p.40). That does not shrink the layout viewport: any child wider than the column still widens the layout viewport on iOS Safari and Android Chrome, so the whole page can be pinch-zoomed sideways and fixed elements (toast, viewer) misalign. Concrete sources:

1. **`.filehead` has no `min-width: 0` on its middle column.** The row is thumb + `<div class="mid">` + anchor, but the CSS has no `.mid` or `.grow` rule at all. An unconstrained flex item's minimum size is its min-content width. `.meta` text is `size · category · received · dev` (p.1337), built from `raw textContent` with `white-space: nowrap` and `overflow: hidden` (p.180). With a long username (40 chars, allowed by the login `maxlength`) or a long category, the row's min-content plus thumb (44px) plus `Get` link (~50px) exceeds 358px of content width. `text-overflow: ellipsis` never fires because the box is never narrower than its text.
2. **`ul.mKindFilters / #mUserFilters` use `overflow-x: auto`** (p.207) inside `.panel` (p.114). That is fine on its own, but the panel is a flex column inside `#app` (p.86), and flex items default to `min-width: auto`. The scrolling rows set the panel's min-content width to the unclipped chip row (All users + several 40-char usernames), which then pushes the panel wider than the body.
3. **Long username in header.** `.dev` is `text-align: right` (p.87) with a `b` that is a block with no overflow rule, and the header is `display: flex; justify-content: space-between` (p.85). A 40-char name plus the badge cannot wrap and pushes the title.
4. **The working copy fixes some of this ad hoc, not all of it.** The uncommitted diff adds `*, *::before, *::after { min-width: 0; }` (wc line 44), `.grow { flex: 1; min-width: 0 }` (wc 160), `.filehead, .dgroup, .bgroup, .panel, .files { max-width: 100% }` (wc 161), and `overflow: hidden` on `.filehead .grow` (wc 162). It does not touch `.dev b`, `.foot .dest` in a flex row with no min-width, or `.row` stats, and the global `min-width: 0` on every element is a blunt instrument (it also lets grid/flex children shrink below their icon size). Also `.scrolly` (wc 227) hides the scrollbar on desktop and on Android has no edge fade or snap, so users cannot tell there are more chips to the right.
5. **`.vbox` viewer is `height: min(88vh, 860px)` with `padding: 12px` on the overlay** (p.160, 162) and no `safe-area-inset` handling inside the overlay. On notched iPhones the top bar overlaps the status bar area. Video is `width: 100%; height: 100%; object-fit: contain` (p.169) which is fine, but there is no `playsinline` on the generated `<video>`? It is set in JS (p.1133) and the container has no `background: #000` on the overlay body when idle, so white flashes before metadata loads.
6. **`.toast` is fixed with `left: 16px; right: 16px`** (p.152), so it is already 358px wide; it is fine, but it sits over the `Start sync` button while files are picking, and the toast text can be two lines with no `max-width` clamp on iOS.
7. **Landscape / small height**: no `dvh`, no scroll container for the viewer; `height: min(88vh, 860px)` on iOS includes the URL bar area, so the footer actions can sit under the home indicator.

### 1.3 Control density and hierarchy

Counting the controls above the file list on first paint (after one pick):

| Group | Controls | Source |
|---|---|---|
| Stat tiles | 4 (non-interactive) | p.249-254 |
| Source chips | 7 + N custom | p.257, SOURCES p.326-334 |
| Source actions | 2 (`+ Add folder…`, `Clear`) | p.258-261 |
| Type filters | 5 (`All files`, `Photos`, `Videos`, `Documents`, `PDFs`) | p.264, p.335-341 |
| Progress panel | bar, 3 stats, now line, activity details | p.266-279 |
| Sync actions | `Start sync` + `Pause` (hidden) | p.281-282 |
| Tabs | 3 (`Files`, `Duplicates`, `Bin`) + `Refresh` | p.287-291 |
| Kind chips | 4 (`All`, `Photos`, `Videos`, `Documents`) | p.293, `M_KINDS` p.1156-1161 |
| User chips | `All users` + one per account | p.294, p.1300-1306 |

That is **30+ targets and 6 pill/chip groups** before the first file row. Problems:

1. **Two filter taxonomies for the same files.** "Only show" (upload-time, `TYPE_FILTERS`: all/photos/videos/documents/pdf) and Files `M_KINDS` (received-time: all/photos/videos/documents). They use the same words, live 120px apart, and disagree on granularity: `pdf` exists only in the first, `audio` is "Documents" in one and "other" in the other (`typeOf` p.399-405 vs `M_KINDS` p.1158-1160). A user who taps "Photos" under "Only show" and then "Photos" under Files has set two different filters and sees an empty or mismatched result. The state tile click does nothing (no listener is attached to `#statGrid`), so the tiles look like a filter but are not.
2. **"Only show" is a filter on the upload queue, not a source.** It is placed as a peer of "Sources" with a numbered step treatment in the working copy (wc 277-283) even though nothing in the copy explains it changes what gets sent. If the user taps `Camera & Photos` and then `Photos`, the count silently drops; the stat tiles change, but there is no sentence saying "sending 12 of 14".
3. **Source chips mix two jobs.** Tapping a chip with a count re-opens the picker (p.599-603, `pickSource`) and *adds* files to that source; tapping a custom chip removes it (p.613). One chip row, two behaviours, no affordance to remove/clear one source. `Clear` clears everything at once (p.1363-1368).
4. **Progress panel is always present**, even before anything is picked, showing `0 of 0`, `0 B`, `—`, a 0% bar and a collapsed log. That is ~150px of chrome above the `Start sync` button on first paint (see `sync-phone-presync.png`).
5. **`Start sync` sits after the queue and before the file list**, while the source and filter controls are above it. The user's eye travels: tiles → sources → only show → progress → Start → tabs → list. The primary action is not near the pick control and is 58px + 48px stack (Start + hidden Pause) when running.
6. **Tabs and panel share one `.panel`.** When `Duplicates` or `Bin` is selected, the Files kind/user chips remain rendered above (p.293-294 are outside any tab branch), so the Duplicates/Bin lists are filtered by controls that do not apply to them. `refreshDuplicates` and `refreshBin` (p.1228, 1176) re-render `#files` but do not hide `#mKindFilters`/`#mUserFilters`.
7. **Repetitive micro-labels**: `This device`, `Sources`, `Only show`, `Activity log`, `Switch device`, `→ devices/…`, `Wi-Fi`. The UI talks in builder nouns ("Sources", "Only show", "Activity log") rather than user goals ("Choose photos", "Send to computer"). DESIGN.md calls for plain, family-readable copy (DESIGN.md "Copy").
8. **The "This device" naming is now wrong.** It counts pushed-to-computer files grouped by type (`typeOf` p.399), not anything about the phone. The original device-name badge is gone; the username is in the header. The title "This device" tells the user nothing about what the 4 numbers mean.

### 1.4 Visual / token issues

1. **DESIGN.md drift.** DESIGN.md specifies warm paper (`#f4f1ea`, `#fffdf8`, `#e8552d`, 12px radius, stat grid with 1px gaps and 22px counts) but the shipped page uses indigo gradient (`#4f46e5 → #7c3aed`, p.17-18), 16px radius, blue-tinted background `#eef1f8 → #e3e8f4`. There are two sets of `--bg`/`--card` fallbacks in CSS (p.188 `.seg { background: var(--bg, #f3f5fb) }`, p.193 `.dgroup { background: var(--bg, #f9fafe) }`) left over from the paper theme. Either restore the DESIGN.md tokens or update DESIGN.md; do not leave both worlds in the file.
2. **Indigo gradient is used for selection, primary action, progress fill, badges, links, focus ring, and the tab thumb-shadow.** That leaves no single focal colour (`.btn-primary` p.72-76, `.btn-go` p.125-127, `.auth-tab.on` p.70, `.bar i` p.118, `.cell.on` p.98, `.chip.on` p.108, `.filehead a` inline p.1344). Everything looks equally important, which is the main reason the page reads as noisy.
3. **Raw hexes outside tokens**: `#e6e9f5` bar track, `#141b2d` toast, `#0d1220` viewer body, `#f3f4c4`-like bin delete border `#f3c4c4` (p.212), `#cfd6e6` empty text in viewer (p.1149). These will not follow a dark theme.
4. **Tap-target rule is violated**: `.mchip` min-height 34px (p.209), `.segbtn` 40px (p.183/202), `.vclose` 40px (p.172), `.iconbtn` 40px (wc 203), `.btn-ghost` in `.binrow` 40px (p.211). PRODUCT.md and DESIGN.md both say ≥44px.
5. **Transitions on `button` include `transform` and `box-shadow` and run on every `:active`** (p.43-44) including the huge primary button; with `prefers-reduced-motion` the rule is `transition: none` only (p.212), which is good, but `button:active { transform: scale(.985) }` still fires and can cause jitter with iOS double-tap-zoom.
6. **No dark mode at all**: no `prefers-color-scheme`, and `<meta name="theme-color" content="#f4f1ea">` (p.6) is the paper token, not the shipped indigo.

### 1.5 Correctness / state bugs visible on the phone page

1. **Password stored in plain `localStorage`** (`ps_pin`, p.469, restored p.1399-1409). Anyone with the phone unlocked and DevTools (or a shared browser) reads it. PRODUCT.md says this is not real auth, but the page should at least keep it only per-tab / session or document it clearly; it is a privacy smell on a family device.
2. **User filter is computed from already kind-filtered items** (p.1279-1306): `users` list shrinks when a kind is chosen, and `if (!users.includes(mUser)) mUser = "all"` silently resets the user whenever the selected account has no files of that kind. Fine, but the chips are rebuilt on every refresh, losing scroll position and focus.
3. **`refreshFiles()` runs `refreshBinBadge()` + `/api/duplicates` + `/api/files?all=1` on every call**, and `startSync` calls it every 4 files (p.1040) and at the end. On a 3000-file library that is 3 full JSON fetches per 4 uploads. `/api/files?all=1` returns every account's full list with no pagination (`files_handler` p.324-341). No spinner, no abort of the previous request: overlapping responses can arrive out of order and repaint stale data.
4. **Statistics double count during upload.** `updateProgress` adds `doneFiles` + uploading items' `sent` bytes, but `doneBytes` is incremented by `item.file.size` on done, and failed files also add their full size to `doneBytes` (p.1041-1046), so the bar and `statBytes` jump to include failed bytes. Failed files increment `doneFiles` too (p.1045), so `loaded a of b` counts failures as sent.
5. **Pause is not a real pause.** `stopSync` sets `state.paused = true` and the worker returns at the next chunk boundary (p.875, p.1006). In-flight fetches are not aborted (`state.abort` is declared p.368 and never used). An index already incremented past a paused check is lost: the worker returned, and after `startSync` re-runs, `state.items` is recreated from `queuedItems()` (p.985) and every already-sent file is re-hashed/re-checked against `/api/received`; files not in received (e.g. from another account) are re-uploaded. Resume restarts the whole loop and goes through every file again. `Pause` also disappears (`stopBtn` hidden p.1056) and the start button says `Resume sync` but will re-upload.
6. **"Done" message counts wrong** (p.1064): `doneFiles - failed - skipped` counts duplicates in `skipped` but also increments `doneFiles` for failed files; with failures the "new" number is off.
7. **Duplicate check before upload hashes the file twice** for <=128MB files (`sha256Hex` in worker p.1038 and again inside `uploadItem` p.889): the full file is read into memory as `ArrayBuffer` twice before the first chunk is sent. A 120MB video stalls with no progress line for several seconds.
8. **Upload progress row is replaced on every 500ms tick** (`renderQueueList` p.715-723 rebuilds all rows' `innerHTML`), and it lives in a `max-height: 200px` scroll box (p.132). With 3 workers, progress only shows the first few rows; there is no per-file cancel; no ETA; no aggregate "3 of 24 · 12.4 MB/s".
9. **gRPC-Web has no request timeout.** `grpcUploadChunk` (p.825-837) waits on `fetch` forever if Wi-Fi drops mid-request; the retry loop's `for attempt < 30` only runs when the promise rejects. On iOS Safari backgrounding the tab may freeze the fetch for minutes, during which nothing happens and the UI says "Uploading…".
10. **Background handling is absent**: no `visibilitychange`, no Wake Lock request, no `beforeunload` warning while `state.running`. iOS suspends JS on lock; Android Chrome may throttle. Users lock the phone and come back to a stuck `Uploading…`.
11. **Viewer**: image `<img>` has no loading state or skeleton (blank white until decoded); the overlay has no focus trap and no focus return to the triggering row; `Escape` works, but there is no swipe-down/close handle on touch; the close button is 40px; PDFs are put in `<iframe>` with `inline=1` and fail silently on iOS Safari (it only displays the first page and cannot scroll in some versions; the download link is the fallback but buried). Videos have `preload="metadata"` and use `playsinline` — good; Range/206 is supported by the server (http_api.rs:443-490) — good. `vName`/`vMeta` show raw `category` which can be empty for duplicates (p.1252 passes `category: ""`).
12. **Bin**: Restore/Purge have no pending/disabled state; Purge uses native `confirm()` (p.1206) which is styled by the browser and blocks the JS thread. Bin rows show `deleted_at` raw ISO string, and "day(s) left" reads robotically. Bin thumbnails use `/api/bin/{id}/preview` without `device=`, and that handler takes no device (http_api.rs:671) — fine, but the URL includes `?device=` in the page unnecessarily (p.1194).
13. **Error / empty / loading states are static text** (`.empty` p.149): "Loading…" (p.295) is shown once; a failed fetch leaves the old list on screen until replaced; there is no retry button in the empty state, only the small `Refresh` at the top.
14. **Duplicate rows are not tappable to the right target**: clicking `.dghead` opens the first copy's viewer (p.1252) but `.copies` lines are plain text and not links; there is no "show me this file" or delete action.
15. **Accessibility**: `#vOverlay` has `role="dialog"` but no `aria-label`/`aria-modal` focus handling; `#vBody` empty text uses `color:#cfd6e6` on `#0d1220` (okay) but `#vFoot` links lack `aria-label` for "Download"; tabs use `aria-selected` but no `aria-controls`/`tabindex` roving; stat tiles are divs; icon button `Refresh` has a `title`/`aria-label` in the working copy only (wc 310), HEAD is a text button; color contrast of `--muted #566178` on `--bg #eef1f8` is ~5.5:1 (okay), but `--accent` on `--accent-soft` for 11px badges is ~4.1:1 (below AA for small text); `.chip .cnt` white on `--accent` ~4.8:1 (okay).
16. **Copy issues**: "No matching files in…" / "Found N file(s) in Camera & Photos" pluralisation; "Pick a source above to begin." when the source row may be scrolled off; "Switch device" when it logs out; `→ devices/…` path shown with arrows; `Keep files for 30 days` etc.
17. **File list metadata is a run-on**: `${fmtSize} · ${category} · ${received} · ${dev}` (p.1337). `received` is the raw server timestamp format; `category` is the internal source key or label; `dev` is the slug. This is the longest string in the row and the main overflow driver.
18. **No search, no sort, no date grouping, no bulk actions.** On a phone with hundreds of received files, finding one requires scrolling a flat list sorted by server order (`received` descending from `files_handler`).
19. **`localStorage.setItem("ps_device")` is the username, not the slug**, and URLs pass `device=` with the username where the server accepts either (http_api.rs:68-86). Works, but the destination footer is derived from `j.folder` and strips the prefix with a regexp (p.464), showing `devices/<slug>` — internal jargon.
20. **`/api/files?all=1` is unauthenticated** (files_handler line 326: `all=1` bypasses `device_from`), and `/api/duplicates`, `/api/bin` are unauthenticated too. LAN-only is the threat model (PRODUCT.md), but the phone page shows other accounts' files by default with all user chips; a family member sees other people's filenames. Consider defaulting to own user with "All users" behind a chip labeled clearly.

### 1.6 Flow issues on a phone

- First paint: login → auto-login with saved password → app. The first screen after login shows 4 zero tiles, 7 source chips, 5 filters, an empty progress panel and a disabled Start button. The user must know to tap a source chip; the disabled `Start sync` gives no hint why it is disabled.
- Picking on Android: `pickSource` falls back to a multi-file system picker (comment p.518-520, `isAndroid` p.521). The comment says Android Chrome can't use `showDirectoryPicker` over plain HTTP; but PRODUCT says HTTPS `*.my.local-ip.co` is the default. On HTTPS Android Chrome ≥ 105 `showDirectoryPicker` exists, yet the code *always* uses the fallback for Android (`if (!supportsPicker || isAndroid)`, p.523). So the "Camera & Photos" chip opens the Android document picker where the user must navigate to DCIM, rather than the photo picker. Conversely, on iOS Safari there is no `showDirectoryPicker`, and `<input type=file accept="image/*,video/*">` opens the Photos picker with multi-select — that is the good path. The source chips' labels promise folders ("Camera & Photos", "Screenshots", "Bluetooth") that the iOS picker cannot navigate to; the picker shows recent items / Recents in the Files app instead.
- After picking, each source chip shows a count badge, but there is no preview of *what* will be sent. The stat tiles show totals, and `Only show` filters silently.
- `+ Add folder…` (`pickAnything`, p.575) always tries `showDirectoryPicker`, so on iOS it goes to `fallbackFolderPick` with `exts: null` and `accept` empty — the iOS file picker lets the user pick files from Files app; on Android it opens the file picker. So "+ Add folder…" is actually "add files", not folder, on both phones.
- `Clear` wipes the picked set with no confirm and no undo.

---

## 2. Proposed modern, calm mobile UI structure

Goal: one obvious action, three visual blocks, 44px targets, no horizontal overflow at 320–430px, and every piece of state has a designed empty/loading/error variant. Keep the single-file, no-build constraint.

### 2.1 Principles

1. **One primary action per screen, one accent.** Pick the paper-warm tokens from DESIGN.md (or commit to indigo; do not keep both). Reserve the strong accent fill for the `Send` button and the selected segment; everything else is neutral with accent text/outline. Update DESIGN.md to match the chosen world before touching colours.
2. **Ask, then show progress, then show what arrived.** Split the screen into three zones with persistent section order:
   - **Send card** (top): pick photo/files, optional "Only these types" inside a bottom sheet, review count, primary `Send N files` button. This is the only place upload controls live.
   - **Sending card** (appears only while a job is active or just finished): one progress bar, one line of summary, expandable per-file list. Replaces the always-on progress panel.
   - **Library card** (below): segmented `Files · Duplicates · Bin`, compact toolbar (search, sort, filter), list.
3. **One filter vocabulary.** A single `KIND` map (all, photos, videos, documents, audio, other) is shared by send-filter and library-filter. Send filter becomes an optional "Types" control inside the picker sheet, not a peer section. Library filter is a single row of kind chips + unread "All users" select.
4. **Pick first, explain later.** First paint (nothing picked) is: title, account chip, one big `Choose photos` card explaining what happens ("They go to devices/rahul on this computer"), and the Library below. No zero-state progress panel, no stat grid of zeros.
5. **Every state is designed**: first-run/empty, picking (scanning), ready, sending (with per-file progress, pause, cancel), paused, done (success/partial/failed with retry), library loading (skeleton rows), library empty, library error (message + Retry), offline/server-unreachable banner, login error.
6. **Overflow-safe by construction**: `min-width: 0` on every flex/grid child that holds text; all media `max-width: 100%`; no element with intrinsic width > 100% (chips scroll inside a clipped container that itself has `min-width: 0` and `max-width: 100%`); `overflow-x: clip` on `body` (not `hidden`, which creates a scroll container) plus a test assertion that `document.documentElement.scrollWidth <= innerWidth` at 320/360/390/430.

### 2.2 Information architecture (top to bottom)

```
┌─────────────────────────────────────────┐
│ Photo Sync        [rahul ▾]  [● server] │  header 56px, account menu = switch/logout
├─────────────────────────────────────────┤
│ ┌─ Send ──────────────────────────────┐ │
│ │  [ Photos ]  [ Files ]  [ Folder ]  │ │  three big source tiles (not 7 chips)
│ │  Tap Photos to choose from your       │ │
│ │  camera roll.                         │ │
│ │                                       │ │
│ │  ┌ picked summary (only if >0) ────┐ │ │
│ │  │ 12 photos · 48 MB   [View] [Clear]│ │ │  "View" opens preview sheet
│ │  └──────────────────────────────────┘ │ │
│ │  Types: All ▾   (opens bottom sheet)  │ │  one compact control, not 5 chips
│ │  [       Send 12 files        ]       │ │  56px, primary, sticky-safe
│ └──────────────────────────────────────┘ │
│                                           │
│ ┌─ Sending (only when active/done) ────┐ │
│ │ ████████████░░░░  8 of 12 · 31 MB/s  │ │
│ │ IMG_2043.jpg   4.2 / 8.0 MB  [Cancel]│ │  current files only (3 workers)
│ │ ▸ See all 12 files                    │ │  expands to full per-file list
│ │ [ Pause ]                             │ │  replaces primary while sending
│ └──────────────────────────────────────┘ │
│                                           │
│ ┌─ Library ───────────────────────────┐ │
│ │ [ Files | Duplicates 3 | Bin 1 ] [↻] │ │  segmented, 44px
│ │ [🔍 Search]       [Newest ▾] [Filter]│ │  one toolbar row, collapses to icons
│ │ (kind chips)  (user select)           │ │  shown only on Files tab
│ │ ─────────────────────────────────── │ │
│ │ ▣ IMG_2043.jpg                       │ │  thumb 56px, name 1 line,
│ │   8.0 MB · today · rahul       ⋯     │ │  meta 1 short line, overflow menu
│ │ ▣ report.pdf  …                      │ │
│ └──────────────────────────────────────┘ │
└─────────────────────────────────────────┘
```

### 2.3 Send card details

- **Source choices: 3 tiles, not 7 chips.** The seven entries in `SOURCES` (p.326-334) are mostly guesses about where a phone stores files. Replace the chip row with three large tiles that map to what the browser can actually do:
  - **Photos & videos** — on Android Chrome HTTPS: `showDirectoryPicker` not needed; use `<input type=file accept="image/*,video/*" multiple>` which opens the Android Photo Picker (`ACTION_PICK_IMAGES`) on Chrome 108+, and on iOS Safari opens the Photos picker with multi-select. This avoids SAF navigation entirely. Desktop Chrome keeps the directory picker for the same tile if `showDirectoryPicker` exists and the UA is not a phone.
  - **Files** — `<input type=file multiple>` (Android SAF document picker; iOS Files picker). Covers documents, downloads, screenshots picked from Recents.
  - **Folder** — only when `showDirectoryPicker` exists (desktop / Android Chrome on HTTPS with `isSecureContext`); otherwise hide the tile rather than silently opening a file picker (`pickAnything` p.575 currently lies about this on phones).
  - Keep the 7 `SOURCES` as "quick accepts" mapping onto the Photos/Files tiles: e.g. a small `Photos` vs `Videos` choice inside the Photos tile if needed; never render seven chips. The source `category`/`source` strings sent to the server can stay unchanged (e.g. `camera`, `documents`) by deriving them from the tile + detected file types; no server change needed.
- **iOS picker notes in the UI**: a one-line hint under the Photos tile: "iPhone shows your recent photos. To send older ones, pick them in Photos or Files." (The iOS picker is a system sheet; the page cannot filter it.) For "Files", hint "Choose from iCloud Drive, On My iPhone, or Recents."
- **Android picker note**: on plain `--http` Android (no `showDirectoryPicker`, no secure context, no `crypto.subtle`), the page still works because the photo picker is just `<input>`; hashing falls back to server-side and the dedupe pre-check is skipped (the page already handles `crypto.subtle` absence in `sha256Hex` p.816-823).
- **Picked summary** replaces the stat tiles. It shows `N files · size`, the split `X photos · Y videos · Z docs`, a `View` button (opens the preview sheet — see 3.x) and `Clear`. No always-on tiles. If a user wants the type breakdown they tap `View`.
- **Types control**: a single compact pill `Types: All` that opens a bottom sheet with checkboxes (Photos, Videos, Documents, PDFs, Audio, Other) and a `Done` button. This is the old "Only show", moved out of the main scroll. It filters the *picked* set before sending; the summary updates to "sending 12 of 14". Selected types persist in `localStorage` as `ps_types`.
- **Send button**: full-width 56px, `Send 12 files · 48 MB`; disabled only when 0 files, with a helper line above it explaining why ("Choose photos or files to send"). While sending it is replaced by the progress card; while paused it becomes `Resume`.
- **Source memory**: store the last used tile, last type filter, and last successful username in `localStorage`; on next visit preselect the tile focus and types.

### 2.4 Bottom sheet for sources, preview, and type filter

A single reusable sheet component (no library): `position: fixed; inset: auto 0 0 0; border-radius: 20px 20px 0 0; max-height: 85dvh; padding-bottom: max(16px, env(safe-area-inset-bottom));` with a backdrop, a grab handle, focus trap, `aria-modal="dialog"`, and close on backdrop tap / `Escape` / swipe-down on the handle. Uses:

1. **Type filter sheet** (from `Types: All`): checkbox list with counts of picked files per type, `All` toggle, `Done`.
2. **Preview sheet** (from `View`): grid of picked thumbnails (object URLs created from `File` objects — `URL.createObjectURL`, revoked on close; no upload) with per-item remove `×` and Select all/none. This gives users a chance to drop the accidental 400MB video before sending.
3. **File actions sheet** (from `⋯` in library rows and from the viewer): `Open`, `Download`, `Copy name`, `Show in list` (for duplicates), `Delete to Bin` (when allowed), `Save to Files` (iOS: use the download link with `download` attr; iOS Safari prompts "Download" into Files).
4. **Account sheet** (from header `rahul ▾`): `Switch account`, `Log out`, `Send to: devices/rahul` (show destination plainly, not as an arrow path).

One sheet element in HTML, open/close by functions, content rendered into it. Keep it under 80 lines of CSS/JS.

### 2.5 Sending card details

- **Header row**: `Sending 8 of 12` left, `31 MB/s` right, thin 6px progress bar (not 12px). Percent from `sentBytes / totalBytes` where `sentBytes` counts only bytes actually acknowledged; failed files show as `failed` and do not inflate bytes (fix bug 1.5.4).
- **Current files** (max 3 rows): thumbnail or file icon, name (ellipsis), `4.2 / 8.0 MB`, per-file mini bar, and a `Cancel` per row (calls `CancelUpload` gRPC-Web or aborts the HTTP fetch; server `cancel_upload` at store.rs:1023 deletes the session tmp).
- **Pause/Resume**: real pause — stop scheduling new chunks, let in-flight chunk finish, keep offsets; Resume continues from the acknowledged offset without re-hashing. `Pause` is a secondary button; `Cancel all` is in an overflow or a text link.
- **Collapsed/expanded**: `▸ See all 12 files` toggles the full list (queued/sent/skipped/failed with icons). The activity log moves into this expanded view behind `Show details` — never on the main scroll.
- **Done state**: one line `Sent 10 · 2 already on computer · 0 failed`, a `Done` button that collapses the card, and `Retry 2 failed` if any. Toast is not the only completion signal.
- **Pause/resume + background**: see 3.1.

### 2.6 Library card details

- **Segmented control**: 44px tall, neutral track, selected segment raised with a 1px border and accent text. Badges only when >0 (`Duplicates 3`, `Bin 1`). `Refresh` becomes an optional pull-to-refresh gesture plus a small icon button (44px) in the toolbar; remove the always-visible Refresh button (p.291).
- **Toolbar** (Files tab only): `Search` input (expandable; filters client-side on the already-fetched page), sort select (`Newest`, `Oldest`, `Largest`, `Name A–Z`), and a `Filter` button opening a sheet with kind + user + source. On the narrowest phones show Search icon + Sort icon and move the Filter into the search row to avoid a third row. Hide the whole toolbar on Duplicates and Bin tabs.
- **Filters**: one compact row of kind chips (All / Photos / Videos / Documents) with counts — keep from current `mKindFilters` but make chips 44px high and `scroll-snap`, add a right-edge fade. User filter: replace the 1+N chip row with a native `<select>` labeled `All users` (44px) — this removes the widest overflow source (long usernames in chips) and the chip rebuild churn. Default `All users` to the current user when there are other accounts; "All users" is a distinct option.
- **Row**: 56px thumb (rounded 10px), name (1 line ellipsis), meta short line `8.0 MB · 2h ago · rahul` (relative time, one separator, no category unless different from name extension), trailing `⋯` 44px button opening the actions sheet; tapping the row opens the viewer. The `Get` anchor moves into the actions sheet and the viewer (keep the row tap = open). Use `date` formatting with `Intl.RelativeTimeFormat` or a tiny helper; `received` raw string goes away.
- **Pagination / incremental**: `/api/files?all=1` returns everything; the phone page can render the first 100 rows and append 100 on `IntersectionObserver` sentinel. No server change needed; with a large library the JSON is still parsed once. (Optional server `?limit=&offset=`; see 3.7.)
- **Empty state**: icon + "Nothing here yet" + "Photos you send will show up here." (if no files at all) vs "No files match these filters." + `Clear filters` button (if filtered). Loading: 4 skeleton rows (grey blocks) instead of "Loading…". Error: "Couldn't load files." + `Try again`.
- **Duplicates tab**: group card with thumb, first copy name+user, `×3`, expanding copy lines as tappable rows that preview *that* copy; an action `Open first` and `Delete extra copy to Bin` if backend allows (today only loopback `DELETE /api/files/{name}` — note the constraint; on the phone a delete would need a non-loopback route, see 3.6).
- **Bin tab**: row with thumb, name, `8 MB · deleted 2 days ago · 28 days left`, buttons `Restore` (primary-ghost) and `⋯` (Delete permanently inside sheet with a custom confirm dialog, not native `confirm()`). Pending state on Restore/Purge: button shows a spinner and is disabled; optimistic removal with rollback on failure.

### 2.7 Viewer improvements

- Full-bleed dark overlay (`background: #0b0e17`, not translucent), content fills `100dvh`; top bar respects `env(safe-area-inset-top)`, bottom bar `env(safe-area-inset-bottom)`. On phones use the full screen rather than an 88vh white box; the white `.vbox` chrome looks like a modal dialog on a dark page (p.162-163).
- Header: `×` close (44px), filename (1 line), `⋯` actions menu. Meta moves to a single line under the name only when expanded (size · date · sender).
- Media: image with `object-fit: contain` centred; pinch-zoom via CSS `touch-action: pinch-zoom` and natural scroll; video `controls playsinline preload="metadata"` with poster fallback; PDF: try `<iframe>`, on iOS Safari show an "Open PDF" link instead (iOS iframe PDF support is limited) and keep Download; text preview with `<pre>` and max width; unknown types: icon + "No preview" + `Download`.
- Loading: spinner in the media area until `load`/`loadeddata`; error: "Couldn't load this file" + `Download`.
- Swipe-left/right between files in the current list (optional, cheap: keep `viewerList` and `viewerIndex`, handle `touchstart/touchend` delta > 60px). Skip on first release if time-constrained.
- Focus trap: on open, focus the close button; on close, return focus to the row that opened it. `aria-label="Preview of IMG_2043.jpg"` on the dialog.
- `history.pushState` on open so Android back / iOS back gesture closes the viewer rather than leaving the page (and `popstate` closes).

### 2.8 States matrix (implement every cell)

| Area | Loading | Empty | Error | Success |
|---|---|---|---|---|
| Login | button "Logging in…" disabled | — | inline `.error` under fields, keep values | app shown, toast "Signed in" |
| Send/pick | "Reading 12 files…" in summary | "Choose photos or files" helper + Send disabled | "Couldn't read those files: …" + Try again | `N files · size` summary + Send enabled |
| Sending | — | — | per-file failed row + "Retry failed" | "Sent N · M already here" card, collapses |
| Library | 4 skeleton rows | "Nothing here yet" / "No matches" + Clear filters | "Couldn't load files." + Try again | list |
| Duplicates | skeleton | "No duplicates yet." | "Couldn't load duplicates." + Try again | groups |
| Bin | skeleton | "Bin is empty. Deleted files stay 30 days." | "Couldn't load bin." + Try again | rows |
| Viewer | spinner | — | "Couldn't load this file" + Download | media |
| Global | — | — | offline banner "Can't reach the computer. Same Wi-Fi?" with Retry | hide banner |

Offline detection: `navigator.onLine` is unreliable on LAN (it stays true when the router is up but the server is unreachable); use a lightweight `/api/health` ping every 10s while idle and on `visibilitychange`, and on fetch network failure show the banner. On the next successful request hide it.

### 2.9 Layout and overflow rules (concrete)

- `body { overflow-x: clip; max-width: 100%; }` and `*, *::before, *::after { box-sizing: border-box; }` (already). Remove the global `min-width: 0` fix; apply it only to text-bearing flex children (`.row-main`, `.meta`, `.nm`, `.now`, `.dev`, `.uc-label`, `.uc-actions`).
- Every flex row: `> * { min-width: 0 }` where the child contains text; images/icons `flex: none`.
- Every horizontal scroller (`.chips.scrolly`, `.mfilters`): `max-width: 100%; min-width: 0;` and its parent `min-width: 0; overflow: hidden;`.
- Header: `.dev { min-width: 0; max-width: 50% }`; `#devName { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; display: block }`; account name becomes a button with a chevron.
- Long strings: `overflow-wrap: anywhere` on names in sheets and viewer meta; `.nm` single-line ellipsis in rows only.
- Use `100dvh` (`min-height: 100dvh`) for login and viewer; fallback `100vh` first.
- Test: `scripts/cdp.py eval` with a mobile emulation (or `document.documentElement.scrollWidth`) at widths 320, 360, 390, 430 and a 40-char username fixture.

---

## 3. Prioritized feature improvements for phone users

Effort: S (< half a day), M (1–2 days), L (3+ days). Impact: high/med/low. Order is the recommended sequence.

| # | Feature | Why phone users need it | Effort | Impact |
|---|---|---|---|---|
| 1 | **Overflow + tap-target + hierarchy cleanup** (section 2.1–2.9, Tasks 1–8) | Page currently zooms sideways and has 30+ controls; everything else sits on top of this | M | High |
| 2 | **Per-file upload progress, cancel, and honest totals** | Users watch one bar and cannot tell which photo is stuck; fix counting bugs (1.5.4, 1.5.6) | M | High |
| 3 | **Real pause/resume (offset kept, no rehash) + AbortController** | Current Pause discards in-flight work and re-runs the whole queue; bad on flaky Wi-Fi | M | High |
| 4 | **Background keep-alive** (`navigator.wakeLock` while sending, `visibilitychange` status, warn on leave) | Phone locks in pocket; iOS suspends JS, Android throttles. Wake Lock works on Android Chrome HTTPS and iOS Safari 16.4+ (Screen Wake Lock); no-op where unsupported. Also show "Keep this screen on and app open" hint. | S | High |
| 5 | **PWA: web manifest + service worker shell cache + install prompt** | Home-screen icon, offline shell, no URL typing next time. Needs HTTPS (default) and 2 new files (`manifest.webmanifest`, `sw.js`) + 2 routes in `http_api.rs` + icons. iOS: apple-touch-icon, `display: standalone`, status-bar style. | M | High |
| 6 | **Share target (Android Chrome PWA) + iOS Shortcut note** | Share photos from Gallery directly to the app (`share_target` in manifest, POST multipart or GET with files; SW `fetch` handler hands files to the page). On iOS, Web Share Target is unsupported — document the "Add to Home Screen → Share sheet appears if manifest share_target supported (iOS 16.4+ for web apps?)" limitation and provide a Shortcut that opens the URL instead. | M | High (Android) / Low (iOS) |
| 7 | **Dark mode** via `prefers-color-scheme` and manual toggle | Night use; one set of CSS variables, no layout change | S | Med |
| 8 | **Preview before send** (thumbnail grid sheet, remove items, select all) | Prevents accidental 4K video uploads; gives confidence | M | Med |
| 9 | **Search, sort, and relative dates in library** | Hundreds of files; currently flat list only | S–M | High |
| 10 | **Bulk select + delete to Bin** | Clearing old arrivals from the phone; needs server change: `DELETE /api/files/{name}` is loopback-only (http_api.rs:727). Add `POST /api/bin` (body `{device, names:[stored_as]}`) or allow non-loopback with device header — security note: network is already trusted LAN, but call it out. | M (UI) + S (server) | Med |
| 11 | **Source memory** (last types, last account, last tile) | Less tapping every visit | S | Med |
| 12 | **Accessibility pass**: focus trap in sheets/viewer, aria-labels, 44px targets, contrast, reduced-motion, focus return, keyboard nav for tabs | Family users include older adults; PRODUCT.md requires it | S–M | Med |
| 13 | **Bottom sheet actions + custom confirm** | Replaces native `confirm()` and cramped row buttons | S | Med |
| 14 | **Pagination / incremental render** | `?all=1` with thousands of files re-renders every 4 uploads; render 100 at a time. Optional server `?offset=&limit=` later. | S | Med |
| 15 | **Duplicate and Bin improvements** (tappable copies, pending states, thumbnails) | polish | S | Low–Med |
| 16 | **Web Share Target "receive" from other apps on iOS** | not supported by Safari; skip and document | — | — |
| 17 | **HTTPS-only features**: `showDirectoryPicker` (folder tile) on Android Chrome over HTTPS, `crypto.subtle` fast hash | default server mode already HTTPS; ensure the folder tile appears only when `isSecureContext` | S | Low |

Notes and risks for the non-obvious ones:

- **Background**: no browser API guarantees completion when the tab is killed (iOS after ~30s in background). The server already resumes by acknowledged offset (`upload_chunk` in store.rs and `ChunkOutcome::AlreadyHas`/`OffsetAhead`), so a killed tab can resume if the user re-picks the same files and the page keeps the same `upload_id`? Currently `upload_id` is random per run (p.871). Persist `upload_id + name + size + lastModified` per file in IndexedDB/localStorage so a resumed run can reuse the server session. With `File` handles unavailable after a reload on iOS, the user must re-pick; then keys match and resume works. This is a small addition: store `ps_pending` map.
- **PWA/service worker**: the server serves `/` with `cache-control: no-store` (http_api.rs:159-160); the SW should cache the shell with a versioned cache, network-first for API, cache-first for `/`. Needs `Service-Worker-Allowed` not required if `sw.js` at root. iOS Safari supports SW since 11.3; install via "Add to Home Screen". Avoid caching `/api/*`.
- **Share target** on Android needs `method: POST` and `enctype: multipart/form-data`; the SW intercepts and stores files in Cache API or IndexedDB and redirects to `/?shared=1`; the page reads them on load. Cap size (IndexedDB can store large blobs on Chrome; be careful with 100MB+ videos — stream via `POST` straight to `/api/upload` from the SW is not allowed because the SW has no user credentials problem? It can forward to `/api/upload` with `X-Device` from localStorage — SW can read localStorage? No, SW cannot access localStorage; pass device via query or store in IndexedDB). Note this in Task 10.
- **Dark mode**: `theme-color` must be updated per scheme with two `<meta name="theme-color" media="(prefers-color-scheme: dark)">`.
- **iOS picker notes**: users expect Camera roll; the `<input accept="image/*,video/*" multiple>` opens the Photos picker with multi-select (good). The Files picker's "Recents" contains screenshots/downloads. No way to programmatically open "Screenshots" album; remove false promises from labels.
- **Accessibility**: `--accent` `#4f46e5` on `--accent-soft` `#eef0ff` for 11px text is ~4.6:1; check badges. Large text scale (`-webkit-text-size-adjust: 100%` already), dynamic type on iOS via `text-size-adjust` not applicable; ensure no fixed-height text containers clip at 200% zoom.

---

## 4. Implementation tasks in order

Each task is small, lands independently, and has an acceptance check. Do them in order; tasks 1–3 are the foundation and must keep the page working when applied one at a time. Test with `python3 scripts/cdp.py` (Chrome DevTools Protocol helper, `scripts/cdp.py` header) or a phone-width browser. Use the Samsung SM-S921B (PRODUCT.md evidence) for picker/background checks.

### Task 1 — Overflow harness + baseline fixture
- Add a dev-only snippet? No new files necessarily: use `scripts/cdp.py eval <url> "document.documentElement.scrollWidth + 'x' + innerWidth"` and a seeded user with a 40-char username and long filename/category.
- Check the login and app screens at 320, 360, 390, 430.
- **Acceptance**: command prints equal widths on `HEAD` except the known overflow cases (document them in the task notes). If a local server isn't available, start `cargo run -- --http --port 8765` per README. No source file changes in this task except optionally a tiny comment.

### Task 2 — Layout foundation (min-width, clip, safe areas, dvh)
- Replace `overflow-x: hidden` on `body` (p.40) with `overflow-x: clip`; add `width: 100%` and `min-height: 100dvh` fallback.
- Remove the global `*, *::before, *::after { min-width: 0; }` from the working copy (wc 44) and add targeted `min-width: 0` to `.row-main`, `.meta`, `.nm`, `.now`, `.dev`, `.uc-label`, `.uc-actions`, `.foot .dest`, `.panel`, `.files`, `.mfilters`.
- Add `max-width: 100%; min-width: 0; overflow: hidden` on `.mfilters` parent `.panel`; `.mfilters` keeps `overflow-x: auto`.
- Header `.dev { min-width: 0; max-width: 55%; } .dev b { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }`.
- Viewer: `.vbox { height: min(88dvh, 860px); padding: env(safe-area-inset-top) … }` or full-screen mobile via `@media (max-width: 600px) { .voverlay { padding: 0 } .vbox { height: 100dvh; border-radius: 0; } }`; respect safe-area insets in `.vhead/.vfoot`.
- **Acceptance**: at 390px and a 40-char username, `document.documentElement.scrollWidth === window.innerWidth`; the file row meta ellipsizes; viewer footer not under home indicator (visual check on iPhone/landscape).

### Task 3 — Tokens: one world, dark mode, tap targets
- Decide the token set: either follow DESIGN.md (paper) or update DESIGN.md to the indigo world. Replace raw hexes (list 1.4.3) with variables. Add `:root[data-theme]` and `@media (prefers-color-scheme: dark)` with an explicit manual toggle stored in `localStorage` (`ps_theme`), two `theme-color` metas.
- Raise all interactive targets to ≥44px: `.mchip`, `.segbtn`, `.vclose`, `.iconbtn`, `.binrow` buttons, `.linkbtn`. Remove `button:active { transform }` for the primary button or keep only `opacity` press.
- **Acceptance**: no raw hex outside `:root` (grep), disabled button contrast checked, every button ≥44px via `getBoundingClientRect().height`; dark scheme screenshot passes.

### Task 4 — Header + account sheet + destination copy
- Replace `.dev` with an account button `rahul ▾` opening the account sheet; move `Switch device` (rename "Log out") and destination path into it as `Sends go to devices/rahul on this computer`.
- `#transportBadge` becomes a small status dot + label that only shows protocol on tap (plain language; protocol is a status, not a headline per PRODUCT.md).
- Move `#logoutBtn` from the bottom to the sheet; footer becomes a single quiet line or disappears.
- **Acceptance**: no `Switch device` button on the main scroll; account sheet opens/closes with focus trap; destination path readable without `→`.

### Task 5 — Send card: three tiles, picked summary, Send button
- Replace `#sourceChips` (7 chips), `.actions`, `#statGrid`, and `#typeFilters` on the main scroll with the Send card: three tiles (`Photos & videos`, `Files`, `Folder` conditional on `showDirectoryPicker && isSecureContext && !phone`), picked summary row (`N files · size`, `View`, `Clear`), compact `Types: All` button, `Send N files` button.
- Keep `SOURCES`/`TYPE_FILTERS` data as the mapping table, not rendered as chips: `Photos & videos` tile = `camera` source (accept `image/*,video/*`), `Files` tile = `documents`/`everything` mapping by type (`category` computed by ext), `Folder` = `walk` path.
- Remove the `isAndroid` override that blocks the photo picker (p.521-523): use `<input type=file>` for the Photos tile on Android and iOS; use directory picker only for the Folder tile.
- Empty state helper text under the tiles; disable Send with explanation instead of a bare disabled button.
- **Acceptance**: on Android Chrome the Photos tile opens the system photo picker (multi-select); on iOS Safari it opens the Photos picker; picking 12 files shows `12 photos · 48 MB`; Send enabled; no stat tiles or 7 chips on main scroll; overflow still zero.

### Task 6 — Type filter bottom sheet + preview sheet + source memory
- Add the reusable bottom sheet component; `Types: All` opens it with checkboxes and per-type counts; applying updates the summary `sending 12 of 14`.
- `View` opens the preview sheet with thumbnail grid (object URLs), remove per item, select all/none.
- Persist `ps_types` and the last tile in `localStorage`; restore on load.
- **Acceptance**: sheet opens/scrolls/closes on touch and Escape; removing an item updates the count; object URLs revoked after close (`URL.revokeObjectURL` in close); reload keeps the type selection.

### Task 7 — Sending card: honest progress, per-file rows, cancel, pause/resume
- Replace the always-on `.panel` progress block (p.266-279) with the Sending card rendered only when `state.running` or just finished. Move the activity log into the expanded section.
- Fix the accounting: track `sent` bytes only from acknowledgements; `doneFiles` only for done + duplicate; failed gets its own counter; progress = acknowledged bytes / total bytes (failed bytes stay in denominator unless a file is cancelled; show `failed` count separately).
- Per-file `Cancel`: abort the in-flight fetch (`AbortController`), call `fs.Files/CancelUpload` (gRPC-Web envelope with `device, upload_id`), mark `cancelled`, continue other workers.
- Pause: set `state.paused`, let in-flight chunk complete, keep `offset` and `upload_id`; Resume restarts workers for the *remaining* items only (do not recreate `state.items` for already done). Remove the `uploadItemFresh` duplication by passing a `resetId` flag (or keep but reuse).
- Show per-file rows for up to 3 active workers; `▸ See all N files` expands.
- **Acceptance**: pause mid-upload, resume: no file is re-hashed/re-uploaded (check server log/bytes); failed file does not move the bar; cancel removes the server tmp session (verify `/tmp`/store sessions) and the remaining queue completes; done summary counts match.

### Task 8 — Library: segmented tabs, toolbar, single filter row, rows + empty/loading/error
- Move `#mKindFilters`/`#mUserFilters` inside the Files tab content and hide them on Duplicates/Bin. Replace user chips with a `<select>` (`All users` + accounts). Keep kind chips 44px with `scroll-snap` and edge fade.
- Add toolbar: search input (client-side filter on name, 150ms debounce), sort `<select>` (`Newest/Oldest/Largest/Name`), Filter button or fold kind/user into one `Filter` sheet if width < 360.
- Row: use `.row-main` with `min-width: 0`, name + short meta (`size · relative time · device`), `⋯` actions button (44px), row tap opens viewer. Remove inline `Get` anchor from the row (move to actions sheet/viewer).
- Add skeleton (4 rows), error with Retry, empty with Clear filters; cancel previous fetch with `AbortController`; de-dupe in-flight refreshes (ignore stale responses by sequence id).
- **Acceptance**: switching to Duplicates/Bin hides kind/user filters; search narrows the list; row tap opens viewer; `Get` gone from row but download works from the sheet and viewer; empty filter shows `Clear filters`; slow-server simulation shows skeleton not stale list.

### Task 9 — Viewer polish + back-button close + actions sheet
- Full-screen dark viewer on mobile with safe areas; loading spinner; error + Download; `⋯` actions sheet; `history.pushState` close on back; focus trap and focus return; 44px close.
- PDF on iOS: show "Open PDF in new tab" link (a normal anchor to `?inline=1` with `target=_blank`) above the iframe, and keep Download.
- **Acceptance**: Android back closes the viewer and stays on the page; iOS swipe-back closes; keyboard focus returns to row; image error shows Download.

### Task 10 — Background keep-alive + pause safety
- While `state.running`: request `navigator.wakeLock.request('screen')` if present, release on finish/pause; on `visibilitychange` visible while paused/running, update UI to the true state (progress continues if JS alive); show a one-line hint in the Sending card "Keep this screen on while sending" on iOS.
- Add `beforeunload` confirm when `state.running`; persist pending `upload_id` map (`ps_pending`) so a re-pick after a killed tab can resume the server session.
- **Acceptance**: lock phone for 30s mid-upload and unlock — progress continues or the card shows `Resumed`/retry, never a silent stuck bar; closing tab mid-upload prompts; re-picking the same files after reload resumes without re-uploading from zero (log shows `received` offset).

### Task 11 — Error/offline banner + toasts
- Add global banner on fetch network failure or `/api/health` timeout ("Can't reach the computer. Same Wi-Fi?") with Retry; hide on success. Replace `toast` calls for errors with inline messages where the user must act (e.g. send failure), keep toast for confirmation only.
- **Acceptance**: stop the server on the computer (or block Wi-Fi) → banner appears within one poll; restart → banner hides and list refreshes.

### Task 12 — Accessibility + copy pass
- Focus trap in sheets/viewer (one `trapFocus` helper), `aria-label` on icon-only buttons, `aria-controls` + roving tabindex for tabs, `role="tabpanel"`, 44px targets verified, contrast of accent-on-soft for 11px badges fixed (use `--accent-ink` text or darker accent), reduced-motion honoured for all new transitions (`@media (prefers-reduced-motion: reduce) { .sheet, .toast { transition: none } }`).
- Copy: pluralise `file(s)`, replace "Only show", "This device", "Switch device", "Sources", "Activity log"; button states "Sending…", "Pausing…", "Paused — tap Resume"; errors say what to do.
- **Acceptance**: axe-style manual check: tab order reaches all controls, Escape closes sheet/viewer, screen reader announces tab changes; grep for `file(s)` returns none.

### Task 13 — PWA: manifest, icons, service worker, install
- Add `manifest.webmanifest` (name "Photo Sync", `display: standalone`, `theme_color`, icons 192/512 + maskable, `start_url: "/"`), `apple-touch-icon`, `apple-mobile-web-app-capable`. Add `sw.js` at root: precache `/` and icons; network-first for `/api/*` (do not cache), cache-first for shell; versioned cache name; `skipWaiting`/`clients.claim` or an update toast.
- Server: add routes `GET /manifest.webmanifest`, `GET /sw.js`, `GET /icons/*` in `http_api.rs` (static small files; `Service-Worker-Allowed: /` not needed at root; `cache-control: no-cache` for sw).
- **Acceptance**: Lighthouse PWA installable on Android Chrome over HTTPS; iOS "Add to Home Screen" shows icon and opens standalone; offline reload shows the shell with an offline banner (not a blank page); updating `index.html` bumps the SW cache version and shows "New version — reload".

### Task 14 — Share target (Android) + iOS note
- Manifest `share_target: { action: "/share", method: "POST", enctype: "multipart/form-data", params: { files: [{name:"files", accept:["image/*","video/*","application/pdf"]}] } }`. SW `fetch` handler for `POST /share`: read `FormData`, store files in IndexedDB (or Cache), redirect to `/?shared=1`. Page on load reads shared files, populates the Send card as picked (`camera` source), shows preview, user taps Send. Pass account via IndexedDB (SW cannot read localStorage) or show the account chooser if missing.
- Server: `GET /share` route can return `index.html` (SW intercepts POST before network; without SW, POST falls through to a route that returns 405 with a message). Add `POST /share` fallback returning 303 to `/?share_unsupported=1`.
- iOS: Web Share Target is limited; add a short note in the empty Send card/help sheet: "On iPhone, use the Share sheet → Save to Files, then pick Files here." Do not add iOS-specific hacks.
- **Acceptance**: from Android Gallery share sheet, share 2 photos to "Photo Sync" → app opens with them picked; Cancel or Send; large video (>50MB) does not crash the SW (stream via Cache/IndexedDB with size guard, show "Too large to share — pick it in the app" above 200MB).

### Task 15 — Bulk select + delete to Bin (server change)
- Add `POST /api/bin` (JSON `{device, names:[stored_as]}`; resolve slug from `X-Device`; loop over `store.delete_file` for each, return moved/failed) in `http_api.rs` + `store.rs` helper; keep loopback `DELETE /api/files/{name}` as is. Reuse `delete_file` so soft delete semantics (30-day bin, index removal) stay identical.
- Library: long-press or `⋯ → Select` enters selection mode; checkboxes on rows; action bar `Delete to Bin (N)` with a custom confirm sheet ("They stay in Bin for 30 days"); optimistic removal + refresh; disabled while pending.
- **Acceptance**: selecting 3 files and deleting moves them to Bin (`GET /api/bin` shows 3 more), Files list refreshes, Bin tab badge increments; server unit test for the new handler; works from a phone IP (non-loopback).

### Task 16 — Search/sort/pagination completion + polish
- If Task 8 only did client-side search, add incremental render (100 rows + `IntersectionObserver` sentinel) and a "Load more" fallback. Optionally add server `?limit=&offset=&q=` on `/api/files` later (needs index scan; currently returns all anyway — do only if list size > 2000 becomes common).
- Duplicates/Bin polish: tappable copies, pending states, relative dates, remove raw ISO, custom confirm for purge, share sheet.
- **Acceptance**: 5000-file fixture does not freeze rendering; scrolling appends rows; duplicate group copy tap previews that copy; purge confirm is a sheet, not native `confirm()`.

### Task 17 — Cleanup + docs
- Delete dead CSS (`.file`, `.cell`, `.auth-tab` keep; remove unused `.section-label`, paper fallbacks, duplicated `.segbtn` rule, unused `state.abort`, `supportsLocalWrite`, `devAlt`), update DESIGN.md tokens to the shipped theme, add `docs` note for PWA/share-target server routes.
- **Acceptance**: `grep` for removed selectors empty; DESIGN.md matches CSS tokens; `cargo test` still green (if any server tests added); a final screenshot pass of all states in light/dark at 390px.

---

## Verification summary for the whole plan

- Layout: `scrollWidth === innerWidth` at 320/360/390/430 with a 40-char username and long filenames; screenshots (`.impeccable/review/`) refreshed.
- Controls above the file list on first paint: ≤ 8 targets (3 tiles, Types, Send, account, segmented tab, refresh/search), down from 30+.
- Upload: pause/resume does not re-upload acknowledged chunks; cancel removes server session; failed count and bytes are accurate; progress row per active worker.
- Picker: Android Chrome Photos tile opens system photo picker; iOS Safari opens Photos picker; Folder tile hidden where unsupported.
- States: every cell in 2.8 reachable and visually verified.
- PWA: installable on Android over HTTPS; offline shell; share target from Gallery.
- Accessibility: 44px targets, focus trap/return, labels, contrast, reduced motion.
- No source file may be modified by this plan; tasks 15 and 13-14 touch `src/http_api.rs`/`src/store.rs` only additively.
