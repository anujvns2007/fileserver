# Desktop App Improvement Plan

Date: 2026-12-31
Scope: `desktop/index.html`, `src/bin/deskapp.rs`, and small additive changes in `src/http_api.rs` / `src/store.rs`.
Related: `docs/superpowers/specs/2026-12-31-desktop-app-design.md`, `docs/superpowers/specs/2026-12-31-viewers-editing-design.md`, `PRODUCT.md`, `DESIGN.md`.

This is a plan, not code. Do not add new crates to the UI; work with the existing wry + tao shell and single inline HTML file.

---

## 1. Current state and concrete problems

### 1.1 What exists

- Single-page UI in `desktop/index.html` (620 lines, inline CSS + JS IIFE). Views: Overview, Files, Duplicates, Bin, Settings, plus a viewer overlay (photo/video/document/text editing). Tokens: indigo theme (`--accent #4f46e5`, `--accent-2 #7c3aed`, `--bg #f3f5fb`).
- Native shell `src/bin/deskapp.rs`: spawns `fileserver` child, IPC commands `status/start_server/stop_server/pick_folder/copy/open_url/delete_file/save_file/bin_list/bin_restore/bin_purge/admin_files/duplicates/qr`. IPC is implemented by shelling out to `curl` against `http://127.0.0.1:44790`.
- Server APIs already available to the desktop: `/api/admin/files`, `/api/duplicates`, `/api/bin*`, `/api/admin/save`, `/api/qr`, `/api/download?inline=1`, `/api/server/info`, `/api/accounts`, `/api/health`.

### 1.2 Layout and overflow

1. **Grid item has no `min-width: 0`.** `.app { display:grid; grid-template-columns:224px 1fr }` (line 22) and `.main { overflow:auto }` (line 34). A `1fr` grid track defaults to `min-width:auto` (min-content), and the 6-column Files table (lines 191-194) has no scroll wrapper. At the 880px minimum window width (set in `deskapp.rs:299`) the main column grows wider than its track and the page scrolls horizontally; `.top` actions can be pushed off-screen.
2. **Tables have no `table-layout` / column constraints.** `th`/`td` (lines 72-75) rely on content; long filenames use `overflow-wrap:anywhere` on `.nm` (line 78) but the account pill, date and Delete button force a minimum width that exceeds the content area at narrow widths.
3. **Overview QR row** uses inline `display:flex` with a fixed 190px `.qr` plus text (lines 171-179); with a long URL in `#urlFull` and the two buttons the `.row` wraps awkwardly but the `.qr` block has no responsive stack.
4. **Viewer footer** `.vfoot` wraps (line 119), but `input[type=number]` (line 97) has no compact width rule; video trim labels can wrap mid-label at narrow widths.
5. **No loading/skeleton geometry**: when `refresh()` runs the first time nothing marks "loading", so lists pop in after IPC returns.

### 1.3 Noise / duplicated controls / weak hierarchy

1. **Three competing "primary" treatments on one screen**: `.card.accent` (line 52), `.btn.primary` gradient (line 65), `.kindtab.on` gradient (line 87), and `.nav button.on` gradient (line 29). Indigo gradient is used for navigation, filter state, the sync URL card and Start; no single focal action.
2. **Duplicated filters in Files**: `#kindTabs` (`.kindtab`, line 85) and `#accountTabs` (`.tab`, line 88) are two stacked pill rows, both carrying counts, both re-rendered in full on each click (`renderFiles`, lines 313-343). Account tabs are recomputed for the current kind (lines 328-338), so switching kind changes the user filter list and silently resets `accountFilter` to `all` (line 329).
3. **Duplicated refresh affordances**: `#refreshAccounts`, `#refreshDupes`, `#refreshBin` (lines 427-429) all call the same `refresh()`, which already runs every 4 seconds (`setInterval(refresh, 4000)`, line 616).
4. **Duplicated server controls**: `#startBtn`/`#stopBtn` in the top bar (lines 153-154) plus `#saveSettingsBtn` "Save & restart server" (line 228) which does stop-then-start with no pending state; `portInput` (value 443) is the only place the top-bar Start reads its port from (line 421), so "Start" depends on an input in another view.
5. **Status pill has unused busy state**: `.state.busy` exists (lines 44-45) but `setStatus` only ever sets `on`/`off` (lines 279-286). Start disables `#startBtn` for one tick, then the 4-second `refresh()` calls `setStatus()` which re-enables it (`startBtn.disabled = false`, line 285). "Starting…", "Restarting…", "Error: server did not become healthy" are never shown.
6. **Dest path shown twice**: `#destPath` (line 179) and `#settingsDest` (line 218), synchronised manually in `pickFolderBtn` (line 425).
7. **Permanent Delete button on every Files row** (line 342) in danger red; with one row per file this is the loudest thing in the table and there is no bulk select.
8. **Emoji / geometric glyph mix in nav** (lines 135-139: `◎ ▤ ⧉ 🗑 ⚙`): 🗑 renders as a colour emoji while the rest are monochrome text glyphs, with inconsistent visual weight.
9. **`DESIGN.md` no longer describes the desktop or current indigo theme** (it documents the phone "warm paper" tokens). There is no desktop design reference.

### 1.4 Correctness / state bugs visible in the UI

1. **Main-thread blocking IPC during Start.** `handle_ipc` runs synchronously inside the wry IPC handler (`deskapp.rs:307-313`). `cmd_start` polls `/api/health` for up to 12 s with `wait_health` (`deskapp.rs:158`), and `status` does a `curl -m 8` to `/api/server/info`. The webview freezes for the whole start/restart and on every 4 s poll while a request is slow; `.state.busy` can never be shown because the UI thread is blocked.
2. **Wrong URL when certs are missing.** If `server.pem` is absent, `cmd_start` launches the server with `--http` (`deskapp.rs:149-151`) but still builds `lan_url` as `https://…my.local-ip.co` (`deskapp.rs:162-165`). The overview card, copy button and QR then encode a URL that does not work.
3. **Stale LAN URL.** `lan_url` is computed once at start from `lan_ip()` (`deskapp.rs:162`); changing Wi-Fi or DHCP lease does not refresh it, and `status` returns the cached string.
4. **Cert folder in Settings drifts from reality.** `status` does not return `cert_dir` (`deskapp.rs:198-202`), and `#certDirInput` is hard-coded to `value="certs"` (line 225), while the app resolves `certs/` from the bundle or workspace (`deskapp.rs:291-293`). Pressing "Save & restart" sends the literal `"certs"` and can silently move the cert folder.
5. **Bin thumbnails hard-code the port.** Line 396 uses `http://127.0.0.1:44790/api/bin/...` instead of `state.localUrl`, unlike Files (line 341).
6. **Preferences are not persisted.** "Change folder" only mutates JS `state.dest` (line 425); after relaunch `deskapp.rs` always uses `~/PhotoSync` (`default_dest`, line 75). Port and cert dir are likewise lost. Auto-start is an unconditional CLI-flag behaviour (`deskapp.rs:317`) while the approved spec lists "autostart on launch" as a setting; there is no toggle.
7. **Polling re-renders whole lists and regenerates the QR.** Every 4 s `refresh()` re-fetches `qr` over IPC (`renderOverview`, lines 293-299) and replaces `innerHTML` of `#filesBody`, `#dupesBox`, `#binBox` (lines 340-344, 360, 394-401). Keyboard focus on a Delete/Restore button, text selection and hover state are lost, and thumbnail nodes are recreated. The viewer does not pause polling, so opening a file while polling re-renders the table underneath.
8. **Bin state not cleared on stop.** `refresh()` resets `files` and `dupes` when stopped (line 384) but not `binItems`, so the nav badge and list can show stale entries.
9. **Delete toast says "Deleted"** (line 348) although the item moves to the Bin for 30 days; users may think it is permanent.
10. **Duplicates are read-only.** Groups show only text (`first.name`, `copies`, lines 357-368): no thumbnails, no click to view either copy, no action. The card subtitle "same photo from another device" (line 162) is narrower than what `Store::duplicates()` reports (same-account re-sends too).
11. **Accounts show slugs, not names.** `Store::accounts()` returns `device: rec.slug` (`src/store.rs:800-807`); `devices.json` no longer keeps the typed username, so the Overview "Accounts" table labels rows with the folder slug (line 309).
12. **Empty states are not state-aware.** `#filesEmpty` always says "Nothing received yet." (line 195) even when the server is stopped or a filter has no matches; `#accountsBox` says "No accounts yet" (line 183) without distinguishing stopped vs empty. When stopped, the Files/Duplicates/Bin views show stale-empty panels with no explanation.
13. **Purge uses native `confirm()`** (line 407) inside wry and Restore/Purge have no pending/disabled state; double-clicking sends duplicate requests.
14. **Accessibility gaps**: overlay has `role="dialog"` but no `aria-label`, no focus move/return/trap (line 240); nav buttons have no `aria-current`; icon-only controls (viewer `+`/`−`, row Delete) have no `aria-label`; `select` and `:focus-visible` are only styled for `button`/`input` (line 19); `.btn:disabled` exists (line 69) but is rarely used.

---

## 2. Proposed calm UI structure

### 2.1 Principles

- One primary action per screen. The indigo gradient is reserved for that action (Start server, Save changes, Save edited copy). Navigation and filter selection use flat `--accent-soft` + `--accent` text.
- Status is always visible, controls live where their effect is. The top bar carries title + server status pill only; server start/stop and URL/QR live in a single "Server" card on Overview.
- Filters are one row, not two. Each filter is one control type; counts live in the kind segmented control and the account `<select>`.
- Motion and redraw are quiet. Polling updates data in place; focus, selection and scroll are preserved.

### 2.2 Information architecture

Sidebar (unchanged width 224px, `min-width:0` on `.main`):

| Item | Content | Badge |
|---|---|---|
| Overview | Server card (status, Start/Stop, URL, Copy, Open, QR, storage path), summary cards (files, size, duplicates), Accounts list | none |
| Files | Toolbar: kind segmented control, account select, search, sort; file table with thumbnails | total files? no; keep count in page subtitle |
| Duplicates | Grouped cards with thumbnails and "View" action | count when > 0 (optional) |
| Bin | Restorable list, "days left" | count when > 0 (existing `#navBinCount`, keep) |
| Settings | Storage, Network & certificate, Startup, About | none |

Keep the five sections; do not add new top-level sections. "Multi-device overview" lives inside Overview's Accounts table (expand later).

### 2.3 Top bar

- Left: `h1#pageTitle` + `#pageSub` (unchanged ids).
- Right: `#serverState` pill with four states: Stopped (grey), Starting… (amber, `.busy`), Running (green), Error (red, with short reason tooltip). Remove Start/Stop buttons from the top bar; they move into the Overview Server card so the header does not compete with page content.
- When the server is Stopped or Error, every non-Overview view shows a single inline banner "Server is stopped — start it on Overview" with a link/button that switches to Overview, instead of empty tables.

### 2.4 Overview

1. **Server card** (one `.panel`, primary surface):
   - Left: status pill + big sync URL (`code.url`) with Copy and Open buttons; below, a one-line "Storage: `~/PhotoSync` · Change…" link that jumps to Settings.
   - Right: QR (`#qrBox`, 168px) + two lines of instructions (existing copy).
   - Primary action: Start server (when stopped/error) or Stop server (when running, plain button). Disable while pending; show "Starting…" and never re-enable until the IPC resolves or the status says running.
   - When certs are missing and the server is running in plain HTTP fallback, show a warning row "HTTPS certificate not found — phones will use http://<ip>:<port>" and display the actual HTTP URL (fixes bug 1.4.2).
2. **Summary cards**: three cards (Files received + size, Duplicates found + wording "copies skipped, not extra disk usage", Storage used of free space when available). Keep `.card.accent` only on the URL card or drop the accent card entirely now that the Server card is primary — choose: drop `.card.accent`, use neutral cards with indigo numerals.
3. **Accounts** panel: table Account (display name if known, else slug), Files, Size, Last file (derived from `admin_files` in JS, no API change), Folder. Refresh button removed (polling).

### 2.5 Files

- **Toolbar** (single row, wraps on narrow, `.toolbar`): segmented kind control (All / Photos / Videos / Documents, counts on each), account `<select>` with counts (replaces `#accountTabs`; keeps selected account if still present, otherwise All — do not reset unless the account really disappears), search input (filters name + category, case-insensitive, debounced 120 ms), sort `<select>` (Newest, Oldest, Name A–Z, Size largest). No "Refresh" button.
- **Table** inside `.tablewrap { overflow-x:auto }`; `table { min-width: 640px }` only below ~700px content width; sticky header; columns: thumb (44px), Name (+ muted category), Account pill, Size (right-aligned, tabular), Received (short date/time, title with full raw), actions (icon button `⋯` or single `Delete` icon with `aria-label="Move <name> to Bin"`). Delete is a neutral icon button that turns danger on hover/focus, not a solid red button on every row.
- Row click still opens the viewer. Empty states:
  - server stopped → banner (see 2.3)
  - no files at all → "Nothing received yet. Open the sync link on your phone to start." 
  - filter/search empty → "No files match “<query>”." + "Clear filters" link.

### 2.6 Duplicates

- Keep grouped cards but add a 40px thumbnail of the first copy (image inline URL; video glyph for now), group header: `×N` pill, first file name, size, first device, date; copies as a compact list with "View" links. Add a per-group "Open first" action (calls `openViewer`). Copy updated: "Same photo or video uploaded more than once — kept once on disk."
- Empty state distinguishes no files yet vs no duplicates ("No duplicates — every file arrived once.").

### 2.7 Bin

- Same group cards; add thumbnail for images using `state.localUrl` (fix hard-coded port). Replace `days_left` text with "deleted <date> · N days left"; if `days_left <= 3`, use `.pill.warn`. Restore is a normal button, Delete permanently is a danger text button; confirmation uses an inline two-step (button changes to "Confirm delete?" for 4 s) instead of native `confirm()`. Disable buttons while the IPC is in flight.

### 2.8 Settings

Group into `.panel`s with one save model:

1. **Storage**: current folder path, "Change folder…" (rfd picker, updates pending value), free space if available.
2. **Network**: Port (number), Certificate folder (text; prefilled from `status.cert_dir`, not a constant), certificate status line ("Certificate present, expires <date>" or "No certificate — server will run plain HTTP"), "Renew certificate" button (disabled if no cert script), "Open URL" preview.
3. **Startup**: checkbox "Start server when Photo Sync opens" (persisted; replaces the unconditional `deskapp.rs:317` behaviour, default on for backward compatibility), and (later) "Open at login".
4. **About**: version from `status.version` (e.g. `env!("CARGO_PKG_VERSION")` passed from deskapp), storage layout sentence.
- A single sticky footer/row appears only when something is dirty: "Restart server to apply" with Save & restart (primary) and Discard. If the server is stopped, label is "Save". Disable during restart and show "Restarting…".

### 2.9 Color, type, density

- Tokens: keep the existing indigo block in `desktop/index.html` lines 8-14. Document them (plus desktop components) in `DESIGN.md` under a new "Desktop shell" section, or a new `desktop/DESIGN.md`, so the stale warm-paper section does not mislead.
- Use: `--accent-soft` background + `--accent` text for active nav item and active segmented item (no gradient). Gradient only on `.btn.primary`. `--ink` for headings, `--muted` for meta, `--line` hairlines. Keep `--ok/--bad/--warn` and their soft pairs for state only.
- Type: page title 22px/700, section h2 14px/650, body 13-14px, meta 12px, uppercase labels 11px. Tabular numerals on counts and sizes. Use one monochrome 16-18px stroke icon set (inline SVG paths) for nav and row actions instead of mixed glyphs/emoji.
- Density: table row height ~48px, card padding 16px, panel gap 16px, sidebar padding unchanged. Minimum target 32px for desktop pointer controls, 44px for primary actions.
- States: every async action gets pending (disabled + label), success toast, error toast; `.state.busy` and `.state.err` implemented; skeleton rows (three grey lines) only on first load, not on polls.
- Empty/loading/error/stopped states defined for each of the five views.

---

## 3. Prioritized feature improvements

| # | Feature | Why (grounded) | Effort | Impact | Priority |
|---|---|---|---|---|---|
| 1 | Fix layout foundation: `min-width:0`, scroll-wrapped table, responsive Server card, viewer footer | Overflow bugs in 1.2; blocks everything else | S | High | P0 |
| 2 | Non-blocking IPC + status states (starting/error, no 4 s re-enable) | UI freezes up to 12 s on start (`deskapp.rs:307-313`, `wait_health`); `.state.busy` unused | M | High | P0 |
| 3 | Correct URL on HTTP fallback + refresh LAN URL when it changes; return `cert_dir`, `version`, `https` in `status` | Wrong QR/link when certs missing (`deskapp.rs:149-165`); Settings cert drift | S | High | P0 |
| 4 | Calm restructure: remove top-bar Start/Stop, single Files toolbar (kind segmented + account select + search + sort), single save model, remove per-view Refresh buttons | Duplicated controls and filters in 1.3 | M | High | P1 |
| 5 | Polling that preserves UI: refresh only active view, skip while viewer open or `document.hidden`, update list HTML only when data changed, QR fetched only when URL changes | `refresh()` re-renders innerHTML every 4 s (1.4.7) | S | High | P1 |
| 6 | State-aware empty/stopped/error states + inline two-step purge + disabled-while-pending, "Moved to Bin" toast, clear bin on stop | 1.4.8-1.4.13 | S | Medium | P1 |
| 7 | Settings persistence + auto-start toggle (`config.json` under Application Support / `~/.config/PhotoSync`) | Folder/port/cert lost on relaunch; autostart not a preference | M | High | P1 |
| 8 | Quick share / QR from anywhere: a "Share" popover on the Overview URL and a keyboard-friendly Copy; QR cached per URL. Keep QR on Overview only (no new modal) | Existing QR works; avoid extra chrome | S | Medium | P2 |
| 9 | Storage usage + free space: Overview card "X used · Y free" (sum from existing `admin_files`, free space via `df -k` on macOS/Linux in deskapp `status`) | Operators ask "is the disk filling up?"; no terminal | S | Medium | P2 |
| 10 | Drag-and-drop import from Finder into Files view: drop files → upload to a chosen account via existing `POST /api/upload` (multipart, streaming) or a small loopback `POST /api/admin/import` streaming endpoint (do not use `admin_save` base64 JSON, 512 MB in memory) | Biggest operator time-saver; needs one new loopback endpoint | M | High | P2 |
| 11 | Bulk select in Files: row checkboxes + "Select all", action bar (Move to Bin, Restore/Purge in Bin). Loop existing `delete_file` IPC, report partial failures | Delete icon is per-row only; cleaning up is tedious | S | Medium | P2 |
| 12 | Keyboard shortcuts: Cmd/Ctrl+1..5 views, Cmd/Ctrl+F focus search (Files), Esc closes viewer/popover (already Esc for viewer), Cmd/Ctrl+Enter saves settings; shortcut hint in Settings footer | Desktop operator expects these; low code | S | Medium | P2 |
| 13 | Certificate management: show cert expiry, "Renew certificate" runs existing `scripts/renew-cert.sh` (server hot-reloads within ~10 s per script header) and updates status line | Script exists but undiscoverable; Settings has raw cert folder field | M | Medium | P3 |
| 14 | Duplicates actions: open first/copy in viewer, thumbnail; optional "Keep first, purge others" is out of scope (sightings have no bytes) | Currently read-only | S | Medium | P3 |
| 15 | Video thumbnails in Files/Bin: hover/first-visible `<video preload="metadata">` seek+capture to canvas cached in memory; max 4 concurrent; fallback to glyph. No ffmpeg/server work | Video rows are a bare ▶; no server thumbnailer exists | M | Low-Med | P3 |
| 16 | Multi-device overview: Accounts row expand showing last 5 files per account, last seen, URL/QR per account? (accounts are folders, not live devices). Needs `Store::accounts()` to return stored display name + `last_received`; `devices.json` currently drops the username | Overview accounts table is slug-only (`store.rs:800`) | M | Medium | P3 |
| 17 | Tray icon + close-to-tray (Keep server running when window closed), launch at login | tao 0.38.1 in `Cargo.lock` has no tray API; requires `tray-icon` crate + event-loop work; OS login item is a separate LaunchAgent | L | Medium | P3 (defer) |
| 18 | Update check / in-app update | No updater, unsigned dmg; distribution is manual | L | Low | Defer |
| 19 | Video/photo thumbnail cache on disk and large-list virtualization | Only matters beyond ~1k files; current `admin_files` returns all items and full innerHTML listing | L | Low now | Defer |

Explicitly not proposed: Electron/Tauri migration, real authentication, remote admin, cloud sync, ffmpeg dependency.

---

## 4. Implementation tasks

Order is dependency-first (foundation → correctness → structure → features). Each task is small and has a check. No source changes in this planning task.

### Task 1 — Test harness for desktop UI without a display
- Files: `desktop/index.html` (optional dev-only mock), new `scripts/desktop_screenshot.py` or extend `scripts/cdp.py` usage.
- Add a tiny guard at the top of the IIFE: if `window.ipc` is undefined, install a mock `postMessage` bridge used only for preview in Chrome with fixture data (10 files, 1 dupe group, 2 bin items). Mock code stays out of the production path (checked by `typeof window.ipc === "undefined"`).
- Acceptance: open a local static copy in headless Chrome via `scripts/cdp.py screenshot` at 1120x760 and 880x600; overview renders with fixture data; `window.ipc` provided by wry still takes precedence.

### Task 2 — Layout foundation (no visual redesign yet)
- Files: `desktop/index.html` CSS only.
- `.main { min-width:0 }`; wrap both tables (Files, Accounts) in `.tablewrap { overflow-x:auto; }` with `table { min-width: 600px }` inside; make the QR row stack below 720px using a `.split` grid (`grid-template-columns: 1fr auto`, one column under 720px); give number inputs in `.vfoot` `width:78px`; add `input[type=select]`/`select` styling and `:focus-visible` for `select`.
- Acceptance: at 880x600 on Files, Duplicates, Bin, Settings, Overview, `document.querySelector('.main').scrollWidth <= document.querySelector('.main').clientWidth` (measured via CDP eval) and no element overflows the viewport horizontally (`[...document.querySelectorAll('.panel,.cards,.top')].every(e => e.getBoundingClientRect().right <= innerWidth)`). At 1120x760 unchanged. Screenshot diff reviewed manually.

### Task 3 — Non-blocking IPC in deskapp
- Files: `src/bin/deskapp.rs`.
- Move `handle_ipc` off the UI thread: on each IPC request spawn a thread that computes the result and pushes the JS `window.__ipcResult(id, data)` string to `PENDING`; the event loop already drains `PENDING` every 60 ms. Ensure `Ctx` is `Arc` and locks are not held across `curl` calls (clone `dest/port/cert_dir` first).
- Acceptance: `cargo build --release --bin deskapp` succeeds. In the running app, clicking Start shows the webview responsive (spinner/`busy` text paints) while the server starts; release build starts in <2 s on this Mac. `cargo test` still passes (no Rust logic changed beyond moving the call).

### Task 4 — Honest status + Settings correctness
- Files: `src/bin/deskapp.rs`, `desktop/index.html`.
- `status` returns `running`, `url`, `local_url`, `dest`, `port`, `cert_dir`, `https` (bool: whether cert exists / server launched with TLS), `version` (`env!("CARGO_PKG_VERSION")`), `accounts`. Track whether the last start used `--http`; when `!https`, build the LAN URL as `http://<lan_ip>:<port>` for `url` (or add `url_http`). Recompute `lan_ip` on each start and in `status` when `running` (cheap; cache for 5 s).
- `desktop/index.html`: `#certDirInput` set from `state.cert_dir`; `#portInput` set from `state.port`; remove `#startBtn` port read from `portInput` (use `state.port`); add `.state.busy` and `.state.err` handling in `setStatus`; track a `pending` flag so polling does not override Starting…; show the plain-HTTP warning row when `!state.https`.
- Acceptance: temporarily rename `certs/server.pem`; launch app → Overview shows an `http://` URL, QR decodes to the same, warning visible; restore cert, restart via Settings → `https://` URL returns. Change cert folder in Settings, save, relaunch → Settings shows the chosen folder (from `status.cert_dir`), not `"certs"`. Start from a stopped state: pill shows Starting… until Running; if the fileserver binary is renamed away, Start shows Error with reason and button is re-enabled.

### Task 5 — Preferences file + auto-start toggle
- Files: `src/bin/deskapp.rs` (and `src/bin/deskapp.rs` config module inline), `desktop/index.html` Settings.
- Persist `{dest, port, cert_dir, autostart}` to `~/Library/Application Support/PhotoSync/config.json` (macOS) / `~/.config/PhotoSync/config.json` (Linux) using `serde_json` already in the crate; load in `main`, write on `start_server`/new IPC `save_settings`. Replace the `--no-autostart` check with `config.autostart` default true (keep the CLI flag override). Add a checkbox `#autostartChk` in Settings (Startup panel); only changes take effect next launch.
- Acceptance: pick a new folder, set port 8443, save & restart, quit and relaunch → status.dest and status.port match, server starts on 8443. Uncheck autostart, relaunch → status.running false until Start clicked. Go back to defaults works.

### Task 6 — Calm shell: header, nav, Server card, remove duplicate controls
- Files: `desktop/index.html` HTML/CSS/JS.
- Remove `#startBtn`/`#stopBtn` from `.top` into a new Overview `.panel` "server" with status pill, URL, Copy, Open, QR, storage line, Start/Stop. Replace nav emoji with inline SVG stroke icons (keep `data-view` values and `#navBinCount`). Active nav `.on` = `--accent-soft` background + `--accent` text. Remove `.card.accent` gradient. Remove `#refreshAccounts`, `#refreshDupes`, `#refreshBin`, `#destPath` / `#settingsDest` duplicate (keep one element or bind both from one render function).
- Acceptance: one gradient primary button visible per view (Overview: Start or Save edited not visible; Files/Dupes/Bin: none). Screenshot of Overview at 1120x760 shows the Server card as the focal block; no Start/Stop in header on any view. Clicking each nav item still shows the right title/sub from the existing `titles` map (update Overview sub copy).

### Task 7 — Files toolbar: one filter row, search, sort, account select
- Files: `desktop/index.html`.
- Replace `#accountTabs` pill row with `<select id="accountSel">` (All users, then accounts for current kind with counts). Add `<input type="search" id="fileSearch" placeholder="Search name or category">` and `<select id="fileSort">` with `newest|oldest|name|size`. Kind control keeps counts. State: `{kind, account, query, sort}`; render filters from state; account resets to `all` only if the selected account has no files in the new kind. Debounce search; do not re-render filter controls on every keystroke (only tbody).
- Acceptance: type "vid" in search → rows filter on name/category without losing focus; switch kind → selected account preserved when present; sort by Size puts largest first; counts on kind tabs match `admin_files` items; clear search restores list. Filtered zero results shows "No files match…" with Clear filters link.

### Task 8 — Polling discipline and in-place list updates
- Files: `desktop/index.html`.
- Split `refresh()` into `fetchStatus()` (always) and `fetchData()` (only when running and view is Files/Dupes/Bin/Overview and viewer overlay not open and `!document.hidden`). Skip `qr` IPC unless `state.url` changed or QR box empty. In renderers, skip replacing `innerHTML` when the serialized data string is unchanged (store `lastHash` per list). Pause interval to 8 s when window not focused (optional; at minimum hidden check). Clear `binItems` when stopped. Do not set `startBtn.disabled` from poll.
- Acceptance: with viewer open, wait 10 s → table nodes are not replaced (mark a node with a JS property and check it survives), no `qr` IPC in the IPC log while URL unchanged; with Duplicates view active, files list is not rebuilt; stopping server clears the Bin badge and shows stopped state.

### Task 9 — States, toasts, confirmations, accessibility
- Files: `desktop/index.html`.
- Add per-view stopped banner (link to Overview); `#filesEmpty` text driven by `{stopped, noFiles, filtered}`; Duplicates empty distinguishes no files vs no dupes; Bin `days_left <= 3` warn pill. Disable Restore/Purge/Delete buttons while pending; replace `confirm()` with two-step button ("Delete permanently" → "Confirm?" for 4 s). Toast "Moved to Bin (restorable for 30 days)". Overlay: `aria-label="File viewer"`, move focus to `#vClose` on open and return to triggering row on close, close on Escape (keep). Nav buttons `aria-current="page"` on active. `aria-label` on icon-only viewer buttons (`vZoomIn`, `vZoomOut`, row delete).
- Acceptance: stop server → Files shows banner, Bin badge hidden, no stale rows. Keyboard-only: Tab reaches nav, open file with Enter, Esc closes and focus returns to the row. Purge requires two clicks; first click does not send IPC (check IPC log).

### Task 10 — Settings redesign with single save model
- Files: `desktop/index.html` (uses status from Task 4/5).
- Panels Storage / Network & certificate / Startup / About as in 2.8. Track pending values separately from saved; show dirty footer with "Save & restart" (primary) and "Discard"; label "Save" when stopped; button disabled with "Restarting…" during IPC; show `status.version`. Cert status line: "Certificate present" / "No certificate — plain HTTP" (expiry date only if added in Task 13). Do not expose raw cert path as the primary control — keep the text field under an "Advanced" disclosure or remove it once pick-folder for certs is added; at minimum prefill from `status.cert_dir`.
- Acceptance: changing port shows dirty footer; Discard restores fields; Save & restart sends one `start_server` IPC with `{port, dest, cert_dir}` from pending values and does not send a preceding separate `stop_server` from JS (`cmd_start` already stops the child); while restarting controls disabled; success toast and fields match `status`.

### Task 11 — Storage usage and accounts table improvements
- Files: `src/bin/deskapp.rs` (`status` adds `free_bytes` via `df -k <dest>` parse on macOS/Linux; fallback null), `desktop/index.html`.
- Overview summary: "Storage used X (free Y on disk)" (free shown only when available). Accounts table: derive Last file from `admin_files` (max `received` per device); show display name if `/api/server/info` gains it later, else slug; remove Refresh button.
- Acceptance: `status.free_bytes` non-null on this Mac and roughly equals `df -k ~/PhotoSync`; overview shows used and free; account row Last file matches newest file in Files filtered by that account.

### Task 12 — Duplicates and Bin polish with actions
- Files: `desktop/index.html`.
- Duplicates: thumbnail from `state.localUrl`, "Open" button calls `openViewer` for the first copy (look up in `state.files` by `device` + name/stored_as; if absent, toast "File not found"), copies list shows device + date + source. Update card subtitle copy. Bin: use `state.localUrl` for previews (fix hard-coded 44790), days-left styling.
- Acceptance: clicking Open on a duplicate group opens the viewer with the first copy; Bin images load when server runs on non-default port (test port 8443 via Task 5); stale hard-coded `44790` string no longer appears in `desktop/index.html` (`grep -c 44790 desktop/index.html` is 0).

### Task 13 — Keyboard shortcuts
- Files: `desktop/index.html`.
- Handler: Cmd/Ctrl+1..5 → `showView`; Cmd/Ctrl+F → Files view + focus `#fileSearch` (prevent default only inside app); Cmd/Ctrl+Enter in Settings when dirty → save; Escape closes viewer (existing) and two-step confirms. Do not intercept shortcuts while focus is inside `textarea`/`input` except Escape. Add a muted shortcuts line in Settings About.
- Acceptance: Cmd+2 opens Files; Cmd+F focuses search without browser find; Cmd+Enter saves dirty settings; typing "1" in search does not navigate.

### Task 14 — Cert management (renew + expiry)
- Files: `src/bin/deskapp.rs`, `desktop/index.html`.
- New IPC `cert_info` (read `cert_dir/server.pem`, `openssl x509 -enddate -noout` or parse via `Command`; return `{present, not_after}`) and `renew_cert` (spawn `scripts/renew-cert.sh <cert_dir>` located via `bundled_candidates`; return ok/err). Server already hot-reloads cert files within ~10 s (`src/main.rs:93-119` sets `reload_dir`, `src/quic.rs:76` `cert_reload_stream`), so no restart is needed — verify the reload stream is active on the launched port before relying on it; otherwise restart after renewal. Settings Network panel shows "Certificate expires <date>" (warn under 14 days) and a "Renew certificate" button; refreshes status.
- Acceptance: with cert present, Settings shows a date; clicking Renew runs the script and, if files change, status updates within ~15 s (or after automatic restart); missing cert shows "No certificate — plain HTTP" and Renew attempts download then reports failure clearly if offline.

### Task 15 — Drag-and-drop import
- Files: `src/http_api.rs` (new loopback-only `POST /api/admin/import` streaming multipart reuse of `crate::multipart::parse_streaming`; fields `device` (slug), category `imported`, source `desktop`; records via `Store::record`; returns per-file results), `src/bin/deskapp.rs` (IPC `import_files` taking local paths → streams each file with `curl -F` to 127.0.0.1:44790, or proxy directly? keep the existing curl pattern: `curl -s -F device=... -F file=@path http://127.0.0.1:44790/api/admin/import`), `desktop/index.html` (drop zone on Files view, account select for target, progress list, refresh on completion). Keep files local; do not base64 into JSON (`admin_save` buffers up to 512 MB).
- Acceptance: unittest on `/api/admin/import` (localhost guard 403 from non-loopback if test harness allows, unknown account 400, one jpg lands under the chosen account, duplicate returns duplicate=true); dropping two files on Files shows progress then both rows; dropping a 500 MB file keeps server memory flat (multipart stream). If this grows beyond a day, ship only the endpoint + single-file drop first.

### Task 16 — Bulk select in Files and Bin
- Files: `desktop/index.html`.
- Add checkbox column (header select-all for visible rows, row checkbox; row click elsewhere still opens viewer; stopPropagation on checkbox). Action bar appears above table when `selected.size > 0`: "N selected · Move to Bin · Clear". Loop `delete_file` IPCs sequentially (or small concurrency), count ok/failed, toast "Moved N to Bin" or "N failed". Bin: checkboxes + "Restore selected" / "Delete permanently selected" (two-step confirm).
- Acceptance: select 3 of 5, Move to Bin → 3 rows disappear, Bin badge +3, toast correct; select-all toggles only filtered rows; failure of one (rename a stored file first) still processes the rest and reports it.

### Task 17 — Optional polish (only if time)
- Video thumbnails (hover/visible capture, in-memory cache, fallback glyph); duplicates "Open first" already done in Task 12; multi-device overview (requires `Store::accounts()` to include display name and `last_received`; add unit test in `src/store.rs`); keyboard shortcut hints.
- Tray / launch-at-login / auto-update: separate spec (new dependency or OS integration); explicitly out of this plan's implementation order.

---

## Verification summary for the whole plan

- `cargo test` green after every server-touching task (Tasks 3, 4, 5, 11, 14, 15).
- `cargo build --release --bin fileserver --bin deskapp` and screenshots via `scripts/cdp.py` (mock bridge from Task 1) at 1120x760 and 880x600 for all five views plus viewer.
- Manual smoke on macOS: launch app → autostart running → copy URL → open in browser → Files filter/search/sort → open photo/video/pdf → delete to Bin → restore → purge two-step → change folder/port → restart → quit/relaunch → preferences retained.
- Overlap with existing spec items still open: `docs/superpowers/specs/2026-12-31-desktop-app-design.md` lists "autostart on launch" in Settings (covered by Task 5), and `docs/superpowers/plans/2026-12-30-rust-fileserver-plan.md` is the historical server plan (no need to edit).
