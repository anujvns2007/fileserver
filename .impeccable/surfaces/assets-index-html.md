---
version: 1
slug: "assets-index-html"
primary_target: "assets/index.html"
related_targets: []
---

# Surface: Phone → Computer sync page (`/`)

Scope: login screen + sync screen served at `/`, single self-contained HTML file.
Mode: Operate. Audience: family members on personal phones over home Wi-Fi.
Job: log in with device name + 4-digit PIN, pick source + type filter, sync files to this computer's per-device folder.

## Direction contract

THESIS: A quiet paper-warm work surface where four live count tiles and pill chips make the sync state readable at a glance, refusing the dark "media feed" and the dashboard-chrome default.

OWN-WORLD: Warm off-white ground #f4f1ea, card #fffdf8, ink #2c2a26, hairline #d8d2c4, signal orange #e8552d for selection/primary only, green #2f7d4f for done. One system sans at a fixed scale, tabular numerals.
STORY: "I open the URL, see my device and what I'm about to send, tap a source and a type filter, and press one button; it tells me what's done and where it went."
FIRST VIEWPORT: Header with device + transport badge; four-tile count grid (photos/videos/docs/other) with the active tile outlined; source pills; type filter row; progress bar + counts; log; full-width primary button; destination footer.
FORM: Dealt lead structure "Stat grid + source chips" — code-led sketch `.impeccable/sketches/lead.html` (stat grid, source pills, type filter row, progress, log); seed:5af389c043e95f0e.
FINISH: "unreviewed and undocumented is unfinished; this build ends with the finish review, the verdict, DESIGN.md, and every shipping raster carrying its provenance"
