---
version: 1
name: Photo Sync — warm paper work surface
mode: operate
surface: assets/index.html
---

# Design system — Photo Sync UI

Operate-mode mobile web surface: login screen + sync screen served at `/`.
Code-led build from the chosen lead sketch `.impeccable/sketches/lead.html`
(stat grid + source chips); surface brief at `.impeccable/surface-briefs/home.md`
(seed:5af389c043e95f0e, Operate mode, web).

## World

A quiet, paper-warm work surface. Warm off-white ground, white cards, thin warm
hairlines, one signal orange reserved for selection and the primary action, one
green for completed work. System sans with tabular numerals for counts; no
display type, no decoration. The world enters through palette, the four-tile
count grid (the signature move), and pill chips — never through layout costume.

## Tokens

| Token | Value | Use |
|---|---|---|
| `--bg` | `#f4f1ea` | page ground (Paper theme) |
| `--bg-2` | `#e9e3d6` | page gradient end |
| `--card` | `#fffdf8` | inputs, panels, tiles |
| `--ink` | `#2c2a26` | body text, primary button |
| `--muted` | `#625d54` | secondary text, labels, placeholders |
| `--line` | `#d8d2c4` | hairlines, borders |
| `--accent` | `#b23a0a` | selected chip, active tile outline, progress fill (AA on white) |
| `--accent-2` | `#8f2c09` | gradient depth for primary actions |
| `--accent-ink` | `#ffffff` | text on accent |
| `--accent-soft` | `#fff2ec` | selected stat tile ground |
| `--ok` | `#2f7d4f` | done/success |
| `--bad` | `#b3261e` | errors |
| `--radius` | `16px` | cards; `12px` controls |

Themes (both phone and desktop, switchable in the UI, persisted in `localStorage` `ps_theme`):
`paper` (default, warm ground above), `midnight` (warm charcoal `#1c1917`, amber `#f59e0b`),
`ocean` (`#e9f3f6` / `#0e7490`), `forest` (`#eef4ee` / `#2f7d4f`), `sunset` (`#fdf1ea` / `#b23a0a`).
The app icon and favicon use the same warm-orange gradient (`#c2410c` → `#9a3412`) with an amber
status dot — no purple/violet/cyan.

Type: system stack `-apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, sans-serif`,
fixed scale (19px page title, 30px login h1, 17px primary button, 15–16px body,
13–14px chips, 12px labels/footers, 11–12px tile captions). Tap targets ≥44px;
primary button 56px.

## Components

- **Stat tile grid**: 4 columns, 1px gaps over `--line`, white tiles, 22px tabular
  counts, uppercase 11px captions; the active tile gets `--accent-soft` ground
  and a 2px inset `--accent` outline.
- **Chips**: pill, 1.5px `--line` border, white ground; `.on` is filled
  `--accent` with white text. Sources wrap; type filters scroll horizontally.
- **Ghost buttons**: `.btn-ghost` — white ground, hairline border, 44px min.
- **Primary action**: `.btn-go` / `.btn-primary` — ink ground, white text, 56px.
- **Progress panel**: hairline card containing a 10px bar with `--accent` fill,
  tabular counts row, current-file line, and a collapsible monospace activity log.
- **File list**: rows with a drawn 18px stroke icon (image / video / audio /
  document / other), name, muted meta line, accent "Get" link.
- **Toast**: ink pill, bottom anchored, 2.6s.

## States

Default, hover (desktop pointer), focus-visible (3px `--accent` outline),
active (subtle press scale), disabled (0.35 opacity), loading (button text
"Syncing…" + live progress), error (inline `--bad` text), empty (teaching copy
in the progress line and file list), paused ("Pause"/"Resume sync" states).
`prefers-reduced-motion` disables transitions.

## Motion

Only state feedback: progress width 0.2s, toast fade/translate 0.2s. No
orchestrated page-load motion.

## Copy

Plain, family-readable. No protocol names in commands; transport appears only as
a status badge (`gRPC-Web` / `HTTP`). Errors say what failed and what to do
("Could not reach the server. Same Wi-Fi?", "That name already exists with a
different PIN.").

## Provenance

Sketches in `.impeccable/sketches/` are synthetic composition previews (no
other rasters shipped). Review captures in `.impeccable/review/`.
