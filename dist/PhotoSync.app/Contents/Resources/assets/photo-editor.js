// Shared photo viewer/editor used by the phone page and the desktop app.
// Fit-to-stage preview (whole photo, aspect preserved), pan/zoom, fullscreen, rotate,
// flip, crop, adjustments, filter presets, auto-enhance, vignette, collage builder,
// and export with optional target file size (downscale + quality search, aspect kept).
(function () {
  "use strict";

  const clamp = (v, a, b) => Math.max(a, Math.min(b, v));
  const DEFAULTS = {
    rot: 0, crop: null, bright: 100, contrast: 100, sat: 100, warm: 0,
    gray: false, invert: false, sepia: false, hue: 0, sharp: 0, auto: false,
    flipH: false, flipV: false, vignette: 0,
  };
  // One-tap looks. Each is just a combination of the adjustment controls.
  const PRESETS = {
    vivid: { sat: 140, contrast: 112, bright: 102, warm: 8, sharp: 20, hue: 0, gray: false, sepia: false, invert: false, vignette: 0 },
    soft: { sat: 90, contrast: 92, bright: 106, warm: 12, sharp: 0, hue: 0, gray: false, sepia: false, invert: false, vignette: 0 },
    dramatic: { sat: 110, contrast: 135, bright: 96, warm: -8, sharp: 35, hue: 0, gray: false, sepia: false, invert: false, vignette: 30 },
    cool: { sat: 105, contrast: 105, bright: 100, warm: -35, sharp: 10, hue: 0, gray: false, sepia: false, invert: false, vignette: 0 },
    golden: { sat: 118, contrast: 106, bright: 104, warm: 40, sharp: 10, hue: 0, gray: false, sepia: false, invert: false, vignette: 0 },
    vintage: { sat: 78, contrast: 96, bright: 105, warm: 22, sharp: 0, hue: 6, gray: false, sepia: false, invert: false, vignette: 35 },
    noir: { sat: 100, contrast: 130, bright: 98, warm: 0, sharp: 25, hue: 0, gray: true, sepia: false, invert: false, vignette: 40 },
    fade: { sat: 80, contrast: 84, bright: 110, warm: 6, sharp: 0, hue: 0, gray: false, sepia: false, invert: false, vignette: 0 },
    polaroid: { sat: 112, contrast: 92, bright: 108, warm: 14, sharp: 8, hue: -4, gray: false, sepia: false, invert: false, vignette: 12 },
    cinematic: { sat: 95, contrast: 118, bright: 98, warm: -14, sharp: 15, hue: 0, gray: false, sepia: false, invert: false, vignette: 28 },
  };

  function filterString(s) {
    const f = [];
    if (s.bright !== 100) f.push("brightness(" + s.bright + "%)");
    if (s.contrast !== 100) f.push("contrast(" + s.contrast + "%)");
    if (s.sat !== 100) f.push("saturate(" + s.sat + "%)");
    if (s.warm !== 0) f.push(s.warm > 0 ? "sepia(" + (s.warm * 0.7) + "%) saturate(" + (100 + s.warm * 0.4) + "%)" : "hue-rotate(" + (s.warm * 0.35) + "deg) saturate(" + (100 + s.warm * 0.3) + "%)");
    if (s.gray) f.push("grayscale(100%)");
    if (s.invert) f.push("invert(100%)");
    if (s.sepia) f.push("sepia(100%)");
    if (s.hue) f.push("hue-rotate(" + s.hue + "deg)");
    return f.join(" ") || "none";
  }

  function srcDims(src) {
    return { w: src.naturalWidth || src.width || 1, h: src.naturalHeight || src.height || 1 };
  }

  // Crop rect in source pixel coords.
  function cropRect(s, iw, ih) {
    const c = s.crop;
    if (!c) return { x: 0, y: 0, w: iw, h: ih };
    const x = Math.round(clamp(c.x, 0, 1) * iw);
    const y = Math.round(clamp(c.y, 0, 1) * ih);
    const w = Math.max(1, Math.round(clamp(c.w, 0.01, 1 - c.x) * iw));
    const h = Math.max(1, Math.round(clamp(c.h, 0.01, 1 - c.y) * ih));
    return { x, y, w: Math.min(w, iw - x), h: Math.min(h, ih - y) };
  }

  // Output dimensions after crop + rotation (before any downsizing).
  function outputDims(src, s) {
    const { w: iw, h: ih } = srcDims(src);
    const cr = cropRect(s, iw, ih);
    const swapped = s.rot % 180 !== 0;
    return { w: swapped ? cr.h : cr.w, h: swapped ? cr.w : cr.h };
  }

  // Auto-enhance (levels + gamma), sharpen, vignette — applied to the rendered output.
  function pixelPass(ctx, w, h, s) {
    const needPixels = s.sharp > 0 || s.auto;
    if (needPixels && w >= 2 && h >= 2) {
      let img;
      try { img = ctx.getImageData(0, 0, w, h); } catch (e) { img = null; }
      if (img) {
        const d = img.data;
        if (s.auto) {
          let min = 255, max = 0, sum = 0, n = w * h;
          for (let i = 0; i < d.length; i += 4) {
            const l = 0.299 * d[i] + 0.587 * d[i + 1] + 0.114 * d[i + 2];
            if (l < min) min = l;
            if (l > max) max = l;
            sum += l;
          }
          const lo = Math.max(0, min - 4), hi = Math.min(255, max + 4);
          const range = Math.max(1, hi - lo);
          const mid = clamp((sum / n - lo) / range, 0.05, 0.95);
          const gamma = clamp(Math.log(0.5) / Math.log(mid), 0.6, 1.8);
          const lut = new Uint8ClampedArray(256);
          for (let v = 0; v < 256; v++) lut[v] = Math.round(Math.pow(clamp((v - lo) / range, 0, 1), gamma) * 255);
          for (let i = 0; i < d.length; i += 4) { d[i] = lut[d[i]]; d[i + 1] = lut[d[i + 1]]; d[i + 2] = lut[d[i + 2]]; }
        }
        if (s.sharp > 0) {
          const amt = clamp(s.sharp / 100, 0, 1) * 1.4;
          const src = new Uint8ClampedArray(d);
          for (let yy = 1; yy < h - 1; yy++) {
            for (let xx = 1; xx < w - 1; xx++) {
              const i = (yy * w + xx) * 4;
              for (let c = 0; c < 3; c++) {
                const p = i + c;
                const blur = (src[p - w * 4] + src[p + w * 4] + src[p - 4] + src[p + 4]) / 4;
                d[p] = clamp(src[p] + (src[p] - blur) * amt, 0, 255);
              }
            }
          }
        }
        ctx.putImageData(img, 0, 0);
      }
    }
    if (s.vignette > 0) {
      const g = ctx.createRadialGradient(w / 2, h / 2, Math.min(w, h) * 0.35, w / 2, h / 2, Math.max(w, h) * 0.75);
      g.addColorStop(0, "rgba(0,0,0,0)");
      g.addColorStop(1, "rgba(0,0,0," + clamp(s.vignette / 100, 0, 1) * 0.72 + ")");
      ctx.save();
      ctx.fillStyle = g;
      ctx.fillRect(0, 0, w, h);
      ctx.restore();
    }
  }

  // Draw the source into `canvas` at output size (optionally bounded by maxW/maxH).
  function renderTo(canvas, src, s, opts) {
    const { w: iw, h: ih } = srcDims(src);
    const cr = cropRect(s, iw, ih);
    const swapped = s.rot % 180 !== 0;
    const outW0 = swapped ? cr.h : cr.w;
    const outH0 = swapped ? cr.w : cr.h;
    let scale = 1;
    if (opts && opts.maxW && opts.maxH) scale = Math.min(1, opts.maxW / outW0, opts.maxH / outH0);
    const outW = Math.max(1, Math.round(outW0 * scale));
    const outH = Math.max(1, Math.round(outH0 * scale));
    canvas.width = outW;
    canvas.height = outH;
    const ctx = canvas.getContext("2d");
    ctx.clearRect(0, 0, outW, outH);
    ctx.save();
    const f = filterString(s);
    if (f !== "none") ctx.filter = f;
    ctx.imageSmoothingEnabled = true;
    ctx.imageSmoothingQuality = "high";
    ctx.translate(outW / 2, outH / 2);
    ctx.rotate((s.rot * Math.PI) / 180);
    ctx.scale(s.flipH ? -1 : 1, s.flipV ? -1 : 1);
    const dw = swapped ? outH : outW;
    const dh = swapped ? outW : outH;
    ctx.drawImage(src, cr.x, cr.y, cr.w, cr.h, -dw / 2, -dh / 2, dw, dh);
    ctx.restore();
    pixelPass(ctx, outW, outH, s);
    return canvas;
  }

  function canvasToBlob(c, type, q) {
    return new Promise((resolve) => c.toBlob((b) => resolve(b), type, q));
  }

  function exportBlob(src, s, type, quality) {
    const c = document.createElement("canvas");
    renderTo(c, src, s, null);
    return canvasToBlob(c, type || "image/jpeg", quality == null ? 0.92 : quality);
  }

  // Export a JPEG whose byte size is at most `targetBytes`, keeping aspect ratio.
  // Strategy: shrink dimensions (binary search at q=0.85, largest that fits), then
  // raise quality (binary search 0.5..0.95) for the best look inside the budget.
  async function exportTarget(src, s, targetBytes, onProgress) {
    const full = outputDims(src, s);
    const make = async (scale, q) => {
      const maxW = Math.max(8, Math.round(full.w * scale));
      const maxH = Math.max(8, Math.round(full.h * scale));
      const c = document.createElement("canvas");
      renderTo(c, src, s, { maxW, maxH });
      const blob = await canvasToBlob(c, "image/jpeg", q);
      if (onProgress) onProgress({ scale, q, size: blob.size });
      return { blob, w: c.width, h: c.height, q, scale };
    };
    let r = await make(1, 0.9);
    if (r.blob.size <= targetBytes) {
      // Full resolution fits — push quality up as far as the budget allows.
      let lo = 0.9, hi = 1.0, best = r;
      for (let i = 0; i < 3; i++) {
        const mid = (lo + hi) / 2;
        const t = await make(1, mid);
        if (t.blob.size <= targetBytes) { best = t; lo = mid; } else hi = mid;
      }
      return best;
    }
    // Too big at full resolution: find the largest scale that fits at q=0.85.
    let lo = 0.02, hi = 1.0, bestFit = null;
    for (let i = 0; i < 9; i++) {
      const mid = (lo + hi) / 2;
      const t = await make(mid, 0.85);
      if (t.blob.size <= targetBytes) { bestFit = t; lo = mid; } else hi = mid;
    }
    if (!bestFit) bestFit = await make(0.02, 0.5);
    // Polish quality at that scale.
    let qlo = 0.5, qhi = 0.95, bestQ = bestFit;
    for (let i = 0; i < 5; i++) {
      const q = (qlo + qhi) / 2;
      const t = await make(bestFit.scale, q);
      if (t.blob.size <= targetBytes) { bestQ = t; qlo = q; } else qhi = q;
    }
    return bestQ;
  }

  // ---------- collage ----------
  function drawCover(ctx, img, x, y, w, h, r) {
    const { w: iw, h: ih } = srcDims(img);
    const scale = Math.max(w / iw, h / ih);
    const sw = w / scale, sh = h / scale;
    const sx = (iw - sw) / 2, sy = (ih - sh) / 2;
    ctx.save();
    if (r > 0) {
      ctx.beginPath();
      const rr = Math.min(r, w / 2, h / 2);
      ctx.moveTo(x + rr, y);
      ctx.arcTo(x + w, y, x + w, y + h, rr);
      ctx.arcTo(x + w, y + h, x, y + h, rr);
      ctx.arcTo(x, y + h, x, y, rr);
      ctx.arcTo(x, y, x + w, y, rr);
      ctx.closePath();
      ctx.clip();
    }
    ctx.drawImage(img, sx, sy, sw, sh, x, y, w, h);
    ctx.restore();
  }

  function collageLayout(n, colsOpt, strip) {
    if (n <= 1) return { cols: 1, rows: 1 };
    let cols = colsOpt || (n <= 4 ? 2 : n <= 9 ? 3 : 4);
    if (strip) cols = n;
    cols = clamp(cols, 1, n);
    return { cols, rows: Math.ceil(n / cols) };
  }

  // c: { items:[{img}], cols, strip, gap (0..10 % of cell), bg, radius }
  function buildCollage(items, c, opts) {
    const n = items.length;
    const { cols, rows } = collageLayout(n, c.cols, c.strip);
    let cell = (opts && opts.cell) || 600;
    const maxSide = (opts && opts.maxSide) || 4096;
    const gapPct = clamp(c.gap || 0, 0, 12);
    // Keep the whole canvas within maxSide.
    cell = Math.min(cell, Math.floor(maxSide / (Math.max(cols, rows) + (Math.max(cols, rows) + 1) * gapPct / 100)));
    cell = Math.max(64, cell);
    const gap = Math.round(cell * gapPct / 100);
    const W = cols * cell + (cols + 1) * gap;
    const H = rows * cell + (rows + 1) * gap;
    const cv = document.createElement("canvas");
    cv.width = W;
    cv.height = H;
    const ctx = cv.getContext("2d");
    ctx.fillStyle = c.bg || "#fffdf8";
    ctx.fillRect(0, 0, W, H);
    items.forEach((it, i) => {
      if (i >= cols * rows) return;
      const col = i % cols, row = Math.floor(i / cols);
      const x = gap + col * (cell + gap), y = gap + row * (cell + gap);
      drawCover(ctx, it.img, x, y, cell, cell, c.radius ? Math.round(cell * 0.05) : 0);
    });
    return cv;
  }

  function escHtml(s) {
    return String(s).replace(/[&<>"']/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" }[c]));
  }
  function fmtBytes(n) {
    if (!n) return "";
    if (n < 1024) return Math.round(n) + " B";
    return (n / 1024 >= 1024 ? (n / 1048576).toFixed(1) + " MB" : Math.max(1, Math.round(n / 1024)) + " KB");
  }

  async function loadImageFromUrl(url) {
    let size = 0;
    try {
      const res = await fetch(url);
      if (res.ok) {
        const blob = await res.blob();
        size = blob.size;
        const objUrl = URL.createObjectURL(blob);
        const im = new Image();
        await new Promise((resolve, reject) => { im.onload = resolve; im.onerror = reject; im.src = objUrl; });
        return { img: im, size, objUrl };
      }
    } catch (e) { /* fall through to direct load */ }
    const im = new Image();
    await new Promise((resolve, reject) => { im.onload = resolve; im.onerror = reject; im.src = url; });
    return { img: im, size, objUrl: null };
  }

  // opts: { url, name, saveLabel, downloadHref, keepPng, library(): Promise<[{url,name}]>,
  //         onSave(blob, ext, mime, info) }
  function mount(container, opts) {
    const s = Object.assign({}, DEFAULTS);
    // Collage state
    const c = { items: [], cols: 0, strip: false, gap: 3, bg: "#fffdf8", radius: false };
    let collagePreview = null;
    let pickerOpen = false;
    let libraryCache = null;
    let picking = new Set(); // urls currently in c.items
    let mainObjUrl = null;

    container.classList.add("pe-root");
    container.innerHTML =
      '<div class="pe-stage"><canvas class="pe-canvas" aria-label="Photo preview"></canvas>' +
      '<div class="pe-cropbox" hidden><span class="pe-handle" data-h="nw"></span><span class="pe-handle" data-h="ne"></span><span class="pe-handle" data-h="sw"></span><span class="pe-handle" data-h="se"></span></div>' +
      '<div class="pe-msg" hidden></div>' +
      '<div class="pe-picker" hidden><div class="pe-picker-head"><span>Add photos to collage</span><button class="pe-btn" data-act="closepicker">Done</button></div><div class="pe-picker-grid" data-pickgrid></div><div class="pe-meta">Tap photos to add or remove them. The open photo stays first.</div></div>' +
      '</div>' +
      '<div class="pe-toolbar" role="toolbar" aria-label="Photo tools">' +
      '<div class="pe-tb-group pe-tb-zoom">' +
      '<button class="pe-btn" data-act="zoomout" aria-label="Zoom out" title="Zoom out">−</button>' +
      '<span class="pe-zoom">100%</span>' +
      '<button class="pe-btn" data-act="zoomin" aria-label="Zoom in" title="Zoom in">+</button>' +
      '<button class="pe-btn" data-act="fit" title="Fit to screen">Fit</button>' +
      '</div>' +
      '<span class="pe-sep"></span>' +
      '<div class="pe-tb-group pe-tb-xform">' +
      '<button class="pe-btn" data-act="rotate" aria-label="Rotate 90 degrees" title="Rotate 90°">⟳</button>' +
      '<button class="pe-btn" data-act="fliph" aria-label="Flip horizontal" title="Flip horizontal">⇆</button>' +
      '<button class="pe-btn" data-act="flipv" aria-label="Flip vertical" title="Flip vertical">⇅</button>' +
      '<button class="pe-btn" data-act="crop" title="Crop">✂ Crop</button>' +
      '<button class="pe-btn" data-act="auto" title="Auto enhance">✨ Auto</button>' +
      '</div>' +
      '<span class="pe-spacer"></span>' +
      '<div class="pe-tb-group pe-tb-full">' +
      '<button class="pe-btn" data-act="fullscreen" aria-label="Full screen" title="Full screen">⛶</button>' +
      '</div>' +
      '</div>' +
      '<div class="pe-panel" hidden>' +
      '<div class="pe-tabs" role="tablist">' +
      '<button class="pe-tab on" data-tab="adjust" role="tab" aria-selected="true">Adjust</button>' +
      '<button class="pe-tab" data-tab="effects" role="tab" aria-selected="false">Filters</button>' +
      '<button class="pe-tab" data-tab="crop" role="tab" aria-selected="false">Crop</button>' +
      '<button class="pe-tab" data-tab="collage" role="tab" aria-selected="false">Collage</button>' +
      '</div>' +
      '<div class="pe-pane" data-pane="adjust">' +
      slider("bright", "Brightness", 50, 150, 100, "%") +
      slider("contrast", "Contrast", 50, 150, 100, "%") +
      slider("sat", "Saturation", 0, 200, 100, "%") +
      slider("warm", "Warmth", -100, 100, 0, "") +
      slider("hue", "Hue", -180, 180, 0, "°") +
      slider("sharp", "Sharpen", 0, 100, 0, "%") +
      '</div>' +
      '<div class="pe-pane" data-pane="effects" hidden>' +
      '<div class="pe-chips" style="margin-bottom:6px">' +
      '<button class="pe-chip" data-toggle="gray">B&amp;W</button>' +
      '<button class="pe-chip" data-toggle="sepia">Sepia</button>' +
      '<button class="pe-chip" data-toggle="invert">Invert</button>' +
      '<button class="pe-chip" data-toggle="vignette">Vignette</button>' +
      '</div>' +
      '<div class="pe-chips">' +
      '<button class="pe-chip" data-preset="original">Original</button>' +
      Object.keys(PRESETS).map((k) => '<button class="pe-chip" data-preset="' + k + '">' + k.charAt(0).toUpperCase() + k.slice(1) + '</button>').join("") +
      '</div></div>' +
      '<div class="pe-pane" data-pane="crop" hidden>' +
      '<div class="pe-chips">' +
      '<button class="pe-chip" data-aspect="free">Free</button>' +
      '<button class="pe-chip" data-aspect="1">1:1</button>' +
      '<button class="pe-chip" data-aspect="1.3333">4:3</button>' +
      '<button class="pe-chip" data-aspect="1.7778">16:9</button>' +
      '<button class="pe-chip" data-aspect="0.75">3:4</button>' +
      '<button class="pe-chip" data-act="cropapply">Apply crop</button>' +
      '<button class="pe-chip" data-act="cropcancel">Cancel</button>' +
      '</div>' +
      '<div class="pe-meta">Drag inside the box to move it, drag corners to resize it.</div>' +
      '</div>' +
      '<div class="pe-pane" data-pane="collage" hidden>' +
      '<div class="pe-chips" style="margin-bottom:6px">' +
      '<button class="pe-chip" data-colcols="0">Auto</button>' +
      '<button class="pe-chip" data-colcols="2">2 cols</button>' +
      '<button class="pe-chip" data-colcols="3">3 cols</button>' +
      '<button class="pe-chip" data-colcols="4">4 cols</button>' +
      '<button class="pe-chip" data-colstrip="1">Strip</button>' +
      '<button class="pe-chip" data-coltoggle="radius">Round corners</button>' +
      '<button class="pe-chip" data-act="addphotos">＋ Add photos</button>' +
      '</div>' +
      '<label class="pe-row"><span>Gap</span><input type="range" data-ck="gap" min="0" max="10" value="3" aria-label="Collage gap"><output data-co="gap">3%</output></label>' +
      '<div class="pe-chips" style="margin-top:4px"><span class="pe-meta">Background</span>' +
      swatch("#fffdf8", "White") + swatch("#e9e3d6", "Paper") + swatch("#14110f", "Black") + swatch("#b23a0a", "Accent") +
      '</div>' +
      '<div class="pe-collage-items" data-citems></div>' +
      '<div class="pe-meta">The open photo is first. Add more photos from your library to build a collage; all adjustments and filters still apply.</div>' +
      '</div></div>' +
      '<div class="pe-actions">' +
      '<div class="pe-act-left">' +
      '<button class="pe-btn" data-act="togglepanel" title="Show editing tools">✎ Edit</button>' +
      '<button class="pe-btn" data-act="reset">Reset all</button>' +
      '</div>' +
      '<div class="pe-act-right">' +
      '<select class="pe-select" data-k="saveTarget" aria-label="Save size">' +
      '<option value="0">Original size</option>' +
      '<option value="20">20 KB</option>' +
      '<option value="50">50 KB</option>' +
      '<option value="100">100 KB</option>' +
      '<option value="250">250 KB</option>' +
      '<option value="500">500 KB</option>' +
      '<option value="1024">1 MB</option>' +
      '<option value="2048">2 MB</option>' +
      '<option value="custom">Custom…</option>' +
      '</select>' +
      '<input class="pe-custom" type="number" min="5" max="50000" step="5" placeholder="KB" data-k="customKB" hidden aria-label="Custom target size in KB">' +
      '<span class="pe-estimate" data-est></span>' +
      (opts.downloadHref ? '<a class="pe-btn pe-link" href="' + escHtml(opts.downloadHref) + '" download>Download</a>' : '') +
      '<button class="pe-btn pe-primary" data-act="save">' + escHtml(opts.saveLabel || "Save edited copy") + '</button>' +
      '</div>' +
      '</div>';

    function slider(key, label, min, max, val, unit) {
      return '<label class="pe-row"><span>' + label + '</span><input type="range" data-k="' + key + '" min="' + min + '" max="' + max + '" value="' + val + '" aria-label="' + label + '"><output data-o="' + key + '" data-unit="' + unit + '">' + val + unit + '</output></label>';
    }
    function swatch(color, label) {
      return '<button class="pe-swatch" data-bg="' + color + '" title="' + label + '" aria-label="' + label + ' background" style="background:' + color + '"></button>';
    }

    const stage = container.querySelector(".pe-stage");
    const canvas = container.querySelector(".pe-canvas");
    const cropbox = container.querySelector(".pe-cropbox");
    const panel = container.querySelector(".pe-panel");
    const zoomLabel = container.querySelector(".pe-zoom");
    const msg = container.querySelector(".pe-msg");
    const est = container.querySelector("[data-est]");
    const picker = container.querySelector(".pe-picker");
    const pickgrid = container.querySelector("[data-pickgrid]");
    const citems = container.querySelector("[data-citems]");

    const view = { zoom: 1 };
    let aspect = 0;
    let raf = 0;
    let cropping = false;
    let cropBefore = null;
    let mainImg = null;
    let origInfo = null;

    function activeCollage() { return c.items.length > 1; }
    function currentSource() {
      if (!mainImg) return null;
      if (activeCollage()) {
        if (!collagePreview) collagePreview = buildCollage(c.items, c, { cell: 560 });
        return collagePreview;
      }
      return mainImg;
    }
    function invalidateCollage() { collagePreview = null; schedule(); }

    function setEstimate(text) { if (est) est.textContent = text || ""; }

    function updateCollageUI() {
      container.querySelectorAll("[data-colcols]").forEach((b) => b.classList.toggle("on", !c.strip && String(c.cols) === b.dataset.colcols));
      const stripBtn = container.querySelector("[data-colstrip]");
      stripBtn.classList.toggle("on", !!c.strip);
      const rt = container.querySelector("[data-coltoggle]");
      rt.classList.toggle("on", !!c.radius);
      container.querySelectorAll(".pe-swatch").forEach((b) => b.classList.toggle("on", b.dataset.bg === c.bg));
      citems.innerHTML = c.items.map((it, i) => '<span class="pe-citem">' + escHtml(it.name || "photo") + (i > 0 ? '<button data-removeitem="' + i + '" aria-label="Remove from collage">×</button>' : "") + '</span>').join("");
    }

    function syncSaveTargetUI() {
      const sel = container.querySelector('[data-k="saveTarget"]');
      const custom = container.querySelector('[data-k="customKB"]');
      custom.hidden = sel.value !== "custom";
    }
    function targetBytes() {
      const sel = container.querySelector('[data-k="saveTarget"]');
      if (sel.value === "0") return 0;
      if (sel.value === "custom") return Math.max(5, Number(container.querySelector('[data-k="customKB"]').value) || 0) * 1024;
      return Number(sel.value) * 1024;
    }

    loadImageFromUrl(opts.url).then((res) => {
      mainImg = res.img;
      mainObjUrl = res.objUrl;
      origInfo = { size: res.size, w: res.img.naturalWidth, h: res.img.naturalHeight };
      c.items = [{ img: res.img, url: opts.url, name: opts.name || "photo" }];
      msg.hidden = true;
      updateCollageUI();
      setEstimate((res.size ? fmtBytes(res.size) + " · " : "") + origInfo.w + "×" + origInfo.h);
      schedule();
    }).catch(() => { msg.hidden = false; msg.textContent = "Could not load image"; });

    function dims() {
      const src = currentSource();
      return outputDims(src, s);
    }

    function schedule() { if (!raf) raf = requestAnimationFrame(() => { raf = 0; draw(); }); }

    // Scrollable stage: when the zoomed image is larger than the stage, the stage
    // scrolls (mouse wheel, touch drag, scrollbars) to reach every part of it.
    // At/below fit size the image is centered and the stage does not scroll.
    function draw() {
      const src = currentSource();
      if (!src) return;
      if (cropping) { drawCropPreview(); return; }
      const sw = stage.clientWidth || 1, sh = stage.clientHeight || 1;
      const dpr = Math.min(2, window.devicePixelRatio || 1);
      const { w: bw, h: bh } = dims();
      const fit = Math.min(sw / bw, sh / bh);
      const dispW = Math.max(1, Math.round(bw * fit * view.zoom)), dispH = Math.max(1, Math.round(bh * fit * view.zoom));
      renderTo(canvas, src, s, { maxW: Math.round(dispW * dpr), maxH: Math.round(dispH * dpr) });
      // Scroll area = max(image, stage): the image can be scrolled into view when
      // zoomed past fit; at/below fit it is centered and nothing scrolls.
      const boxW = Math.max(dispW, sw), boxH = Math.max(dispH, sh);
      canvas.style.width = dispW + "px";
      canvas.style.height = dispH + "px";
      canvas.style.left = Math.round((boxW - dispW) / 2) + "px";
      canvas.style.top = Math.round((boxH - dispH) / 2) + "px";
      stage.style.setProperty("--pe-w", boxW + "px");
      stage.style.setProperty("--pe-h", boxH + "px");
      stage.classList.toggle("pe-scrollable", boxW > sw || boxH > sh);
      zoomLabel.textContent = Math.round(view.zoom * 100) + "%";
    }

    // ---- crop mode ----
    function displayBox() {
      const sw = stage.clientWidth, sh = stage.clientHeight;
      const src = currentSource();
      const { w: iw, h: ih } = srcDims(src || { naturalWidth: 1, naturalHeight: 1 });
      const swapped = s.rot % 180 !== 0;
      const fw = swapped ? ih : iw, fh = swapped ? iw : ih;
      const fit = Math.min((sw - 12) / fw, (sh - 12) / fh);
      return { fit, fw, fh, left: (sw - fw * fit) / 2, top: (sh - fh * fit) / 2, dispW: fw * fit, dispH: fh * fit };
    }

    function drawCropPreview() {
      const src = currentSource();
      if (!src) return;
      const b = displayBox();
      const full = Object.assign({}, s, { crop: null, flipH: false, flipV: false });
      renderTo(canvas, src, full, { maxW: Math.round(b.dispW * Math.min(2, window.devicePixelRatio || 1)), maxH: Math.round(b.dispH * Math.min(2, window.devicePixelRatio || 1)) });
      canvas.style.width = Math.round(b.dispW) + "px";
      canvas.style.height = Math.round(b.dispH) + "px";
      canvas.style.transform = "none";
      // Crop mode is always fit-to-stage at scroll origin (no scrolling while cropping).
      stage.style.setProperty("--pe-w", "100%");
      stage.style.setProperty("--pe-h", "100%");
      stage.classList.remove("pe-scrollable");
      stage.scrollLeft = 0;
      stage.scrollTop = 0;
      positionCropBox();
    }

    function positionCropBox() {
      const b = displayBox();
      const r = s.crop || { x: 0.08, y: 0.08, w: 0.84, h: 0.84 };
      cropbox.style.left = (b.left + r.x * b.dispW) + "px";
      cropbox.style.top = (b.top + r.y * b.dispH) + "px";
      cropbox.style.width = (r.w * b.dispW) + "px";
      cropbox.style.height = (r.h * b.dispH) + "px";
    }

    function displayToSource(rect, rot) {
      const r = rot % 360;
      if (r === 90) return { x: rect.y, y: 1 - rect.x - rect.w, w: rect.h, h: rect.w };
      if (r === 180) return { x: 1 - rect.x - rect.w, y: 1 - rect.y - rect.h, w: rect.w, h: rect.h };
      if (r === 270) return { x: 1 - rect.y - rect.h, y: rect.x, w: rect.h, h: rect.w };
      return { x: rect.x, y: rect.y, w: rect.w, h: rect.h };
    }

    function enterCrop() {
      if (!s.crop) s.crop = { x: 0.06, y: 0.06, w: 0.88, h: 0.88 };
      cropBefore = { crop: Object.assign({}, s.crop), rot: s.rot };
      cropping = true;
      cropbox.hidden = false;
      view.zoom = 1;
      drawCropPreview();
    }
    function exitCrop(apply) {
      if (!cropping) return;
      if (apply) s.crop = displayToSource(s.crop, s.rot);
      else if (cropBefore) s.crop = cropBefore.crop;
      cropping = false;
      cropbox.hidden = true;
      if (s.crop && s.crop.w >= 0.999 && s.crop.h >= 0.999 && s.crop.x <= 0.001 && s.crop.y <= 0.001) s.crop = null;
      cropBefore = null;
      schedule();
    }

    let drag = null;
    cropbox.addEventListener("pointerdown", (e) => {
      const h = e.target.dataset.h || "move";
      const b = displayBox();
      drag = { h, sx: e.clientX, sy: e.clientY, r: Object.assign({}, s.crop), dispW: b.dispW, dispH: b.dispH };
      if (cropbox.setPointerCapture) cropbox.setPointerCapture(e.pointerId);
      e.preventDefault();
      e.stopPropagation();
    });
    cropbox.addEventListener("pointermove", (e) => {
      if (!drag) return;
      const dx = (e.clientX - drag.sx) / drag.dispW, dy = (e.clientY - drag.sy) / drag.dispH;
      const min = 0.05;
      let r = Object.assign({}, drag.r);
      if (drag.h === "move") {
        r.x = clamp(drag.r.x + dx, 0, 1 - r.w);
        r.y = clamp(drag.r.y + dy, 0, 1 - r.h);
      } else {
        if (drag.h.indexOf("w") >= 0) { const nx = clamp(drag.r.x + dx, 0, drag.r.x + drag.r.w - min); r.w = drag.r.w + (drag.r.x - nx); r.x = nx; }
        if (drag.h.indexOf("e") >= 0) { r.w = clamp(drag.r.w + dx, min, 1 - r.x); }
        if (drag.h.indexOf("n") >= 0) { const ny = clamp(drag.r.y + dy, 0, drag.r.y + drag.r.h - min); r.h = drag.r.h + (drag.r.y - ny); r.y = ny; }
        if (drag.h.indexOf("s") >= 0) { r.h = clamp(drag.r.h + dy, min, 1 - r.y); }
        if (aspect) {
          const target = aspect / (drag.dispW / drag.dispH);
          if (drag.h.indexOf("e") >= 0 || drag.h.indexOf("w") >= 0) r.h = clamp(r.w / target, min, 1 - r.y);
          else r.w = clamp(r.h * target, min, 1 - r.x);
        }
      }
      s.crop = r;
      positionCropBox();
    });
    const endDrag = () => { drag = null; };
    cropbox.addEventListener("pointerup", endDrag);
    cropbox.addEventListener("pointercancel", endDrag);

    // Drag-to-scroll when zoomed (mouse/pen); touch uses native pan-y/pan-x scrolling.
    let scrolling = null;
    stage.addEventListener("pointerdown", (e) => {
      if (cropping || pickerOpen || e.pointerType === "touch") return;
      if (stage.scrollWidth <= stage.clientWidth && stage.scrollHeight <= stage.clientHeight) return;
      scrolling = { x: e.clientX, y: e.clientY, sl: stage.scrollLeft, st: stage.scrollTop, id: e.pointerId };
      if (stage.setPointerCapture) stage.setPointerCapture(e.pointerId);
      stage.classList.add("pe-grabbing");
      e.preventDefault();
    });
    stage.addEventListener("pointermove", (e) => {
      if (!scrolling) return;
      stage.scrollLeft = scrolling.sl - (e.clientX - scrolling.x);
      stage.scrollTop = scrolling.st - (e.clientY - scrolling.y);
    });
    const endScroll = () => { scrolling = null; stage.classList.remove("pe-grabbing"); };
    stage.addEventListener("pointerup", endScroll);
    stage.addEventListener("pointercancel", endScroll);

    // Double-click toggles 2× zoom; Ctrl/⌘+wheel zooms around the pointer; a plain
    // wheel scrolls the stage natively (no preventDefault) when zoomed past fit.
    stage.addEventListener("dblclick", () => {
      if (cropping) return;
      setZoom(view.zoom > 1 ? 1 : 2);
    });
    stage.addEventListener("wheel", (e) => {
      if (cropping || !(e.ctrlKey || e.metaKey)) return;
      e.preventDefault();
      zoomAround(e.clientX, e.clientY, view.zoom * (e.deltaY < 0 ? 1.1 : 0.9));
    }, { passive: false });
    let pinch = null;
    stage.addEventListener("touchstart", (e) => {
      if (cropping || e.touches.length !== 2) return;
      pinch = { d: dist(e.touches), zoom: view.zoom };
    }, { passive: true });
    stage.addEventListener("touchmove", (e) => {
      if (!pinch || e.touches.length !== 2) return;
      e.preventDefault();
      zoomAround((e.touches[0].clientX + e.touches[1].clientX) / 2, (e.touches[0].clientY + e.touches[1].clientY) / 2, pinch.zoom * (dist(e.touches) / pinch.d));
    }, { passive: false });
    stage.addEventListener("touchend", () => { pinch = null; });
    // Zoom keeping the point under the pointer/fingers in place while the stage scrolls.
    function zoomAround(clientX, clientY, want) {
      const old = view.zoom;
      const next = clamp(want, 0.5, 8);
      if (next === old) return;
      const r = stage.getBoundingClientRect();
      const sx = stage.scrollLeft + (clientX - r.left), sy = stage.scrollTop + (clientY - r.top);
      view.zoom = next;
      draw();
      if (next > 1 && old > 0) {
        const k = next / old;
        const maxX = Math.max(0, stage.scrollWidth - stage.clientWidth);
        const maxY = Math.max(0, stage.scrollHeight - stage.clientHeight);
        stage.scrollLeft = clamp(sx * k - (clientX - r.left), 0, maxX);
        stage.scrollTop = clamp(sy * k - (clientY - r.top), 0, maxY);
      }
    }
    // Zoom buttons: keep the view centred on the same spot and clamp scroll to the new bounds.
    function setZoom(z) {
      const old = view.zoom;
      const next = clamp(z, 0.5, 8);
      const cx = stage.scrollLeft + stage.clientWidth / 2, cy = stage.scrollTop + stage.clientHeight / 2;
      view.zoom = next;
      draw();
      if (old > 0) {
        const k = next / old;
        const maxX = Math.max(0, stage.scrollWidth - stage.clientWidth);
        const maxY = Math.max(0, stage.scrollHeight - stage.clientHeight);
        stage.scrollLeft = clamp(cx * k - stage.clientWidth / 2, 0, maxX);
        stage.scrollTop = clamp(cy * k - stage.clientHeight / 2, 0, maxY);
      }
    }
    // Clamp in case the stage shrinks (resize, toolbar/panel toggle).
    function clampScroll() {
      const maxX = Math.max(0, stage.scrollWidth - stage.clientWidth);
      const maxY = Math.max(0, stage.scrollHeight - stage.clientHeight);
      stage.scrollLeft = clamp(stage.scrollLeft, 0, maxX);
      stage.scrollTop = clamp(stage.scrollTop, 0, maxY);
    }
    function dist(t) { const dx = t[0].clientX - t[1].clientX, dy = t[0].clientY - t[1].clientY; return Math.max(1, Math.sqrt(dx * dx + dy * dy)); }

    function syncSlider(k) {
      const r = container.querySelector('input[data-k="' + k + '"]');
      if (!r) return;
      r.value = s[k];
      const o = container.querySelector('[data-o="' + k + '"]');
      if (o) {
        if (k === "vignette") o.textContent = Math.round(s[k]) + "%";
        else o.textContent = s[k] + (o.dataset.unit || "");
      }
    }
    function syncToggles() {
      container.querySelectorAll("[data-toggle]").forEach((t) => t.classList.toggle("on", t.dataset.toggle === "vignette" ? s.vignette > 0 : !!s[t.dataset.toggle]));
      const auto = container.querySelector('[data-act="auto"]');
      if (auto) auto.classList.toggle("on", !!s.auto);
    }
    function markPreset(name) {
      container.querySelectorAll("[data-preset]").forEach((p) => p.classList.toggle("on", p.dataset.preset === name));
    }

    // ---- picker (collage photos) ----
    async function openPicker() {
      pickerOpen = true;
      picker.hidden = false;
      pickgrid.innerHTML = '<div class="pe-meta">Loading library…</div>';
      if (!libraryCache) {
        try { libraryCache = (opts.library ? await opts.library() : []) || []; } catch (e) { libraryCache = []; }
      }
      picking = new Set(c.items.map((x) => x.url));
      if (!libraryCache.length) { pickgrid.innerHTML = '<div class="pe-meta">No other photos in the library.</div>'; return; }
      pickgrid.innerHTML = "";
      libraryCache.forEach((it) => {
        const b = document.createElement("button");
        b.className = "pe-pick" + (picking.has(it.url) ? " on" : "");
        b.dataset.url = it.url;
        b.title = it.name || "";
        b.innerHTML = '<img src="' + escHtml(it.url) + '" alt="" loading="lazy">';
        b.onclick = () => togglePick(it, b);
        pickgrid.appendChild(b);
      });
    }
    function closePicker() { pickerOpen = false; picker.hidden = true; }
    async function togglePick(it, btn) {
      const idx = c.items.findIndex((x) => x.url === it.url);
      if (idx >= 0) {
        if (idx === 0) { btn.classList.remove("on"); return; } // the open photo stays
        c.items.splice(idx, 1);
        picking.delete(it.url);
        btn.classList.remove("on");
      } else {
        btn.classList.add("on");
        try {
          const res = await loadImageFromUrl(it.url);
          if (!c.items.some((x) => x.url === it.url)) {
            c.items.push({ img: res.img, url: it.url, name: it.name || "photo", objUrl: res.objUrl });
            picking.add(it.url);
          }
        } catch (e) { btn.classList.remove("on"); }
      }
      invalidateCollage();
      updateCollageUI();
    }

    container.addEventListener("click", async (e) => {
      const rm = e.target.closest("[data-removeitem]");
      if (rm) {
        const i = Number(rm.dataset.removeitem);
        if (i > 0 && c.items[i]) { picking.delete(c.items[i].url); c.items.splice(i, 1); invalidateCollage(); updateCollageUI(); }
        return;
      }
      const b = e.target.closest("[data-act]");
      if (b) {
        const act = b.dataset.act;
        if (act === "zoomin") { if (cropping) return; setZoom(view.zoom * 1.25); }
        else if (act === "zoomout") { if (cropping) return; setZoom(view.zoom / 1.25); }
        else if (act === "fit") { view.zoom = 1; if (cropping) drawCropPreview(); else { schedule(); stage.scrollTo(0, 0); } }
        else if (act === "rotate") { s.rot = (s.rot + 90) % 360; if (cropping) drawCropPreview(); else schedule(); }
        else if (act === "fliph") { s.flipH = !s.flipH; if (cropping) drawCropPreview(); else schedule(); }
        else if (act === "flipv") { s.flipV = !s.flipV; if (cropping) drawCropPreview(); else schedule(); }
        else if (act === "crop") { panel.hidden = false; selectTab("crop"); enterCrop(); }
        else if (act === "cropcancel") { exitCrop(false); }
        else if (act === "cropapply") { exitCrop(true); }
        else if (act === "togglepanel") { panel.hidden = !panel.hidden; if (panel.hidden && cropping) exitCrop(true); }
        else if (act === "addphotos") { openPicker(); }
        else if (act === "closepicker") { closePicker(); }
        else if (act === "auto") {
          s.auto = !s.auto;
          if (s.auto) {
            if (s.contrast === 100) { s.contrast = 106; syncSlider("contrast"); }
            if (s.sat === 100) { s.sat = 108; syncSlider("sat"); }
            if (s.sharp === 0) { s.sharp = 25; syncSlider("sharp"); }
          }
          syncToggles();
          schedule();
        }
        else if (act === "fullscreen") {
          const host = container.closest(".overlay, .voverlay") || container;
          const fs = document.fullscreenElement || document.webkitFullscreenElement;
          if (fs) { (document.exitFullscreen || document.webkitExitFullscreen || function () {}).call(document); }
          else { (host.requestFullscreen || host.webkitRequestFullscreen || function () {}).call(host); }
        }
        else if (act === "reset") {
          if (cropping) { cropping = false; cropbox.hidden = true; cropBefore = null; }
          Object.assign(s, DEFAULTS);
          view.zoom = 1;
          ["bright", "contrast", "sat", "warm", "hue", "sharp"].forEach(syncSlider);
          syncToggles();
          markPreset("original");
          schedule();
        }
        else if (act === "save") {
          b.disabled = true;
          const label = b.textContent;
          b.textContent = "Saving…";
          try {
            if (cropping) exitCrop(true);
            const isCollage = activeCollage();
            const fullSrc = isCollage ? buildCollage(c.items, c, { cell: 1200, maxSide: 5000 }) : mainImg;
            const target = targetBytes();
            const info = { collage: isCollage, ext: "jpg", mime: "image/jpeg" };
            let blob;
            if (target > 0) {
              const out = await exportTarget(fullSrc, s, target);
              blob = out.blob;
              info.width = out.w; info.height = out.h; info.quality = Math.round(out.q * 100);
              setEstimate("Saved " + fmtBytes(blob.size) + " · " + out.w + "×" + out.h + " · q" + info.quality);
            } else if (opts.keepPng) {
              blob = await exportBlob(fullSrc, s, "image/png");
              info.ext = "png"; info.mime = "image/png";
            } else {
              const doc = outputDims(fullSrc, s);
              blob = await exportBlob(fullSrc, s, "image/jpeg", 0.92);
              info.width = doc.w; info.height = doc.h;
              setEstimate("Saved " + fmtBytes(blob.size) + " · " + doc.w + "×" + doc.h);
            }
            info.size = blob.size;
            await opts.onSave(blob, info.ext, info.mime, info);
          } catch (err) { msg.hidden = false; msg.textContent = "Export failed: " + err.message; }
          b.disabled = false;
          b.textContent = label;
        }
        return;
      }
      const tab = e.target.closest(".pe-tab");
      if (tab) { selectTab(tab.dataset.tab); return; }
      const tog = e.target.closest("[data-toggle]");
      if (tog) {
        const k = tog.dataset.toggle;
        if (k === "vignette") s.vignette = s.vignette > 0 ? 0 : 40;
        else s[k] = !s[k];
        syncToggles();
        schedule();
        return;
      }
      const pre = e.target.closest("[data-preset]");
      if (pre) {
        const name = pre.dataset.preset;
        if (name === "original") {
          Object.assign(s, { bright: 100, contrast: 100, sat: 100, warm: 0, hue: 0, sharp: 0, gray: false, sepia: false, invert: false, vignette: 0 });
        } else {
          Object.assign(s, PRESETS[name] || {});
        }
        ["bright", "contrast", "sat", "warm", "hue", "sharp"].forEach(syncSlider);
        syncToggles();
        markPreset(name);
        schedule();
        return;
      }
      const asp = e.target.closest("[data-aspect]");
      if (asp) {
        aspect = asp.dataset.aspect === "free" ? 0 : parseFloat(asp.dataset.aspect);
        container.querySelectorAll("[data-aspect]").forEach((a) => a.classList.toggle("on", a === asp));
        if (aspect && cropping && s.crop) {
          const b = displayBox();
          const target = aspect / (b.dispW / b.dispH);
          let w = Math.min(1, s.crop.w, s.crop.h * target), h = clamp(w / target, 0.05, 1);
          w = clamp(h * target, 0.05, 1);
          s.crop = { x: clamp(s.crop.x + (s.crop.w - w) / 2, 0, 1 - w), y: clamp(s.crop.y + (s.crop.h - h) / 2, 0, 1 - h), w, h };
          positionCropBox();
        }
        return;
      }
      const cc = e.target.closest("[data-colcols]");
      if (cc) { c.cols = Number(cc.dataset.colcols) || 0; c.strip = false; invalidateCollage(); updateCollageUI(); return; }
      const cs = e.target.closest("[data-colstrip]");
      if (cs) { c.strip = !c.strip; invalidateCollage(); updateCollageUI(); return; }
      const ct = e.target.closest("[data-coltoggle]");
      if (ct) { c.radius = !c.radius; invalidateCollage(); updateCollageUI(); return; }
      const sw = e.target.closest("[data-bg]");
      if (sw) { c.bg = sw.dataset.bg; invalidateCollage(); updateCollageUI(); return; }
    });

    function selectTab(name) {
      container.querySelectorAll(".pe-tab").forEach((t) => { const on = t.dataset.tab === name; t.classList.toggle("on", on); t.setAttribute("aria-selected", String(on)); });
      container.querySelectorAll(".pe-pane").forEach((p) => { p.hidden = p.dataset.pane !== name; });
      if (name === "crop") enterCrop(); else if (cropping) exitCrop(true);
    }

    container.addEventListener("input", (e) => {
      const r = e.target.closest("input[type=range][data-k]");
      if (r) {
        const k = r.dataset.k;
        s[k] = +r.value;
        const o = container.querySelector('[data-o="' + k + '"]');
        if (o) o.textContent = r.value + (o.dataset.unit || "");
        if (cropping) drawCropPreview(); else schedule();
        return;
      }
      const cg = e.target.closest("input[data-ck]");
      if (cg) {
        c[cg.dataset.ck] = +cg.value;
        const o = container.querySelector("[data-co='" + cg.dataset.ck + "']");
        if (o) o.textContent = cg.value + "%";
        invalidateCollage();
      }
    });
    container.addEventListener("change", (e) => {
      if (e.target.matches('[data-k="saveTarget"]')) {
        syncSaveTargetUI();
        const sel = e.target;
        if (sel.value === "custom") container.querySelector('[data-k="customKB"]').focus();
        return;
      }
    });

    const onFs = () => { if (cropping) drawCropPreview(); else { schedule(); requestAnimationFrame(clampScroll); } };
    document.addEventListener("fullscreenchange", onFs);
    document.addEventListener("webkitfullscreenchange", onFs);
    const ro = new ResizeObserver(() => { if (cropping) { drawCropPreview(); } else { schedule(); requestAnimationFrame(clampScroll); } });
    ro.observe(stage);

    updateCollageUI();
    syncSaveTargetUI();
    markPreset("original");

    return {
      destroy() {
        ro.disconnect();
        document.removeEventListener("fullscreenchange", onFs);
        document.removeEventListener("webkitfullscreenchange", onFs);
        try { if (mainObjUrl) URL.revokeObjectURL(mainObjUrl); } catch (e) {}
        c.items.forEach((it) => { try { if (it.objUrl) URL.revokeObjectURL(it.objUrl); } catch (e) {} });
      },
      getState: () => Object.assign({}, s, { collage: { items: c.items.length, cols: c.cols, strip: c.strip, gap: c.gap, bg: c.bg, radius: c.radius }, saveTargetKB: targetBytes() / 1024, original: origInfo }),
      exportBlob: (type, q) => exportBlob(currentSource(), s, type, q),
      exportTarget: (bytes) => exportTarget(currentSource(), s, bytes),
      addCollageUrl: async (it) => {
        const res = await loadImageFromUrl(it.url);
        c.items.push({ img: res.img, url: it.url, name: it.name || "photo", objUrl: res.objUrl });
        picking.add(it.url);
        invalidateCollage();
        updateCollageUI();
      },
    };
  }

  window.PhotoEditor = { mount, exportBlob, exportTarget, buildCollage, DEFAULTS, PRESETS };
})();
