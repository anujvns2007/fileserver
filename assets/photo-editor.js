// Shared photo viewer/editor used by the phone page and the desktop app.
// Fits the whole photo into the stage (never cropped, aspect preserved), supports
// pan/zoom, fullscreen, rotate, crop, filters and enhancement, and exports a blob.
(function () {
  "use strict";

  const clamp = (v, a, b) => Math.max(a, Math.min(b, v));
  const DEFAULTS = { rot: 0, crop: null, bright: 100, contrast: 100, sat: 100, warm: 0, gray: false, invert: false, sepia: false, hue: 0, sharp: 0, auto: false };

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

  // Auto-enhance (levels + gamma) and sharpen, applied to the rendered output.
  function pixelPass(ctx, w, h, s) {
    if (!s.sharp && !s.auto) return;
    if (w < 2 || h < 2) return;
    let img;
    try { img = ctx.getImageData(0, 0, w, h); } catch (e) { return; }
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

  // Draw the source image into `canvas` at output size (optionally bounded by maxW/maxH).
  function renderTo(canvas, img, s, opts) {
    const iw = img.naturalWidth, ih = img.naturalHeight;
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
    // Before rotation the drawing box has dims (swapped ? outH : outW) x (swapped ? outW : outH).
    const dw = swapped ? outH : outW;
    const dh = swapped ? outW : outH;
    ctx.drawImage(img, cr.x, cr.y, cr.w, cr.h, -dw / 2, -dh / 2, dw, dh);
    ctx.restore();
    pixelPass(ctx, outW, outH, s);
    return canvas;
  }

  function exportBlob(img, s, type, quality) {
    const c = document.createElement("canvas");
    renderTo(c, img, s, null);
    return new Promise((resolve) => c.toBlob((b) => resolve(b), type || "image/jpeg", quality == null ? 0.92 : quality));
  }

  function escHtml(s) { return String(s).replace(/[&<>"']/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" }[c])); }

  // opts: { url, saveLabel, downloadHref, keepPng, onSave(blob, ext, mime) }
  function mount(container, opts) {
    const s = Object.assign({}, DEFAULTS);
    container.classList.add("pe-root");
    container.innerHTML =
      '<div class="pe-stage"><canvas class="pe-canvas" aria-label="Photo preview"></canvas>' +
      '<div class="pe-cropbox" hidden><span class="pe-handle" data-h="nw"></span><span class="pe-handle" data-h="ne"></span><span class="pe-handle" data-h="sw"></span><span class="pe-handle" data-h="se"></span></div>' +
      '<div class="pe-msg" hidden></div></div>' +
      '<div class="pe-toolbar" role="toolbar" aria-label="Photo tools">' +
      '<button class="pe-btn" data-act="zoomout" aria-label="Zoom out" title="Zoom out">−</button>' +
      '<span class="pe-zoom">100%</span>' +
      '<button class="pe-btn" data-act="zoomin" aria-label="Zoom in" title="Zoom in">+</button>' +
      '<button class="pe-btn" data-act="fit" title="Fit to screen">Fit</button>' +
      '<span class="pe-sep"></span>' +
      '<button class="pe-btn" data-act="rotate" aria-label="Rotate 90 degrees" title="Rotate 90°">⟳</button>' +
      '<button class="pe-btn" data-act="crop" title="Crop">✂ Crop</button>' +
      '<button class="pe-btn" data-act="auto" title="Auto enhance">✨ Auto</button>' +
      '<button class="pe-btn" data-act="fullscreen" aria-label="Full screen" title="Full screen">⛶</button>' +
      '<span class="pe-spacer"></span>' +
      '</div>' +
      '<div class="pe-panel" hidden>' +
      '<div class="pe-tabs" role="tablist">' +
      '<button class="pe-tab on" data-tab="adjust" role="tab" aria-selected="true">Adjust</button>' +
      '<button class="pe-tab" data-tab="effects" role="tab" aria-selected="false">Effects</button>' +
      '<button class="pe-tab" data-tab="crop" role="tab" aria-selected="false">Crop</button>' +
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
      '<div class="pe-chips">' +
      '<button class="pe-chip" data-toggle="gray">B&amp;W</button>' +
      '<button class="pe-chip" data-toggle="sepia">Sepia</button>' +
      '<button class="pe-chip" data-toggle="invert">Invert</button>' +
      '<button class="pe-chip" data-preset="vivid">Vivid</button>' +
      '<button class="pe-chip" data-preset="soft">Soft</button>' +
      '<button class="pe-chip" data-preset="dramatic">Dramatic</button>' +
      '<button class="pe-chip" data-preset="cool">Cool</button>' +
      '<button class="pe-chip" data-preset="golden">Golden</button>' +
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
      '</div></div>' +
      '<div class="pe-actions">' +
      '<button class="pe-btn" data-act="togglepanel" title="Show editing tools">✎ Edit</button>' +
      '<button class="pe-btn" data-act="reset">Reset all</button>' +
      '<span class="pe-spacer"></span>' +
      (opts.downloadHref ? '<a class="pe-btn pe-link" href="' + escHtml(opts.downloadHref) + '" download>Download</a>' : '') +
      '<button class="pe-btn pe-primary" data-act="save">' + escHtml(opts.saveLabel || "Save edited copy") + '</button>' +
      '</div>';

    function slider(key, label, min, max, val, unit) {
      return '<label class="pe-row"><span>' + label + '</span><input type="range" data-k="' + key + '" min="' + min + '" max="' + max + '" value="' + val + '" aria-label="' + label + '"><output data-o="' + key + '" data-unit="' + unit + '">' + val + unit + '</output></label>';
    }

    const stage = container.querySelector(".pe-stage");
    const canvas = container.querySelector(".pe-canvas");
    const cropbox = container.querySelector(".pe-cropbox");
    const panel = container.querySelector(".pe-panel");
    const zoomLabel = container.querySelector(".pe-zoom");
    const msg = container.querySelector(".pe-msg");
    const img = new Image();
    img.decoding = "async";
    img.onload = () => { msg.hidden = true; schedule(); };
    img.onerror = () => { msg.hidden = false; msg.textContent = "Could not load image"; };
    img.src = opts.url;

    const view = { zoom: 1, panX: 0, panY: 0 };
    let aspect = 0;
    let raf = 0;
    let cropping = false;
    let cropBefore = null;

    function dims() {
      const iw = img.naturalWidth || 1, ih = img.naturalHeight || 1;
      const cr = cropRect(s, iw, ih);
      const swapped = s.rot % 180 !== 0;
      return { w: swapped ? cr.h : cr.w, h: swapped ? cr.w : cr.h };
    }

    function schedule() { if (!raf) raf = requestAnimationFrame(() => { raf = 0; draw(); }); }

    function draw() {
      if (!img.complete || !img.naturalWidth) return;
      if (cropping) { drawCropPreview(); return; }
      const sw = stage.clientWidth || 1, sh = stage.clientHeight || 1;
      const dpr = Math.min(2, window.devicePixelRatio || 1);
      const { w: bw, h: bh } = dims();
      const fit = Math.min(sw / bw, sh / bh);
      const dispW = Math.max(1, bw * fit * view.zoom), dispH = Math.max(1, bh * fit * view.zoom);
      renderTo(canvas, img, s, { maxW: Math.round(dispW * dpr), maxH: Math.round(dispH * dpr) });
      canvas.style.width = Math.round(dispW) + "px";
      canvas.style.height = Math.round(dispH) + "px";
      canvas.style.transform = "translate(" + view.panX + "px," + view.panY + "px)";
      zoomLabel.textContent = Math.round(view.zoom * 100) + "%";
    }

    // ---- crop mode ----
    function displayBox() {
      const sw = stage.clientWidth, sh = stage.clientHeight;
      const iw = img.naturalWidth, ih = img.naturalHeight;
      const swapped = s.rot % 180 !== 0;
      const fw = (swapped ? ih : iw) * 1, fh = swapped ? iw : ih;
      const fit = Math.min((sw - 12) / fw, (sh - 12) / fh);
      return { fit, fw, fh, left: (sw - fw * fit) / 2, top: (sh - fh * fit) / 2, dispW: fw * fit, dispH: fh * fit };
    }

    function drawCropPreview() {
      if (!img.complete || !img.naturalWidth) return;
      const b = displayBox();
      const full = Object.assign({}, s, { crop: null });
      renderTo(canvas, img, full, { maxW: Math.round(b.dispW * Math.min(2, window.devicePixelRatio || 1)), maxH: Math.round(b.dispH * Math.min(2, window.devicePixelRatio || 1)) });
      canvas.style.width = Math.round(b.dispW) + "px";
      canvas.style.height = Math.round(b.dispH) + "px";
      canvas.style.transform = "none";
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

    // Display-space normalized rect -> source-space normalized rect for the current rotation.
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
      view.zoom = 1; view.panX = 0; view.panY = 0;
      drawCropPreview();
    }
    function exitCrop(apply) {
      if (!cropping) return;
      if (apply) {
        const b = displayBox();
        // Constrain to 1:1 aspect equals display pixels; convert display -> source.
        s.crop = displayToSource(s.crop, s.rot);
      } else if (cropBefore) {
        s.crop = cropBefore.crop;
      }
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
          // aspect is display pixel w/h; normalized target w/h is aspect / (dispW/dispH)
          const target = aspect / (drag.dispW / drag.dispH);
          if (drag.h.indexOf("e") >= 0 || drag.h.indexOf("w") >= 0) {
            r.h = clamp(r.w / target, min, 1 - r.y);
          } else {
            r.w = clamp(r.h * target, min, 1 - r.x);
          }
        }
      }
      s.crop = r;
      positionCropBox();
    });
    const endDrag = () => { drag = null; };
    cropbox.addEventListener("pointerup", endDrag);
    cropbox.addEventListener("pointercancel", endDrag);

    // Pan (when zoomed) + wheel zoom + double-click zoom
    let panning = null;
    stage.addEventListener("pointerdown", (e) => {
      if (cropping) return;
      if (view.zoom <= 1) return;
      panning = { x: e.clientX, y: e.clientY, px: view.panX, py: view.panY };
      if (stage.setPointerCapture) stage.setPointerCapture(e.pointerId);
      e.preventDefault();
    });
    stage.addEventListener("pointermove", (e) => {
      if (!panning) return;
      view.panX = panning.px + (e.clientX - panning.x);
      view.panY = panning.py + (e.clientY - panning.y);
      schedule();
    });
    stage.addEventListener("pointerup", () => { panning = null; });
    stage.addEventListener("pointercancel", () => { panning = null; });
    stage.addEventListener("dblclick", () => {
      if (cropping) return;
      view.zoom = view.zoom > 1 ? 1 : 2;
      if (view.zoom === 1) { view.panX = 0; view.panY = 0; }
      schedule();
    });
    stage.addEventListener("wheel", (e) => {
      if (cropping) return;
      e.preventDefault();
      view.zoom = clamp(view.zoom * (e.deltaY < 0 ? 1.1 : 0.9), 0.5, 8);
      if (view.zoom <= 1) { view.panX = 0; view.panY = 0; }
      schedule();
    }, { passive: false });
    // Touch pinch zoom
    let pinch = null;
    stage.addEventListener("touchstart", (e) => {
      if (cropping || e.touches.length !== 2) return;
      pinch = { d: dist(e.touches), zoom: view.zoom };
    }, { passive: true });
    stage.addEventListener("touchmove", (e) => {
      if (!pinch || e.touches.length !== 2) return;
      e.preventDefault();
      view.zoom = clamp(pinch.zoom * (dist(e.touches) / pinch.d), 0.5, 8);
      if (view.zoom <= 1) { view.panX = 0; view.panY = 0; }
      schedule();
    }, { passive: false });
    stage.addEventListener("touchend", () => { pinch = null; });
    function dist(t) { const dx = t[0].clientX - t[1].clientX, dy = t[0].clientY - t[1].clientY; return Math.max(1, Math.sqrt(dx * dx + dy * dy)); }

    function syncSlider(k) {
      const r = container.querySelector('input[data-k="' + k + '"]');
      if (!r) return;
      r.value = s[k];
      const o = container.querySelector('[data-o="' + k + '"]');
      if (o) o.textContent = s[k] + (o.dataset.unit || "");
    }
    function syncToggles() {
      container.querySelectorAll("[data-toggle]").forEach((t) => t.classList.toggle("on", !!s[t.dataset.toggle]));
      const auto = container.querySelector('[data-act="auto"]');
      if (auto) auto.classList.toggle("on", !!s.auto);
    }

    container.addEventListener("click", async (e) => {
      const b = e.target.closest("[data-act]");
      if (b) {
        const act = b.dataset.act;
        if (act === "zoomin") { if (cropping) return; view.zoom = clamp(view.zoom * 1.25, 0.5, 8); schedule(); }
        else if (act === "zoomout") { if (cropping) return; view.zoom = clamp(view.zoom / 1.25, 0.5, 8); if (view.zoom <= 1) { view.panX = 0; view.panY = 0; } schedule(); }
        else if (act === "fit") { view.zoom = 1; view.panX = 0; view.panY = 0; if (cropping) drawCropPreview(); else schedule(); }
        else if (act === "rotate") { s.rot = (s.rot + 90) % 360; if (cropping) drawCropPreview(); else schedule(); }
        else if (act === "crop") { panel.hidden = false; selectTab("crop"); enterCrop(); }
        else if (act === "cropcancel") { exitCrop(false); }
        else if (act === "cropapply") { exitCrop(true); }
        else if (act === "togglepanel") { panel.hidden = !panel.hidden; if (panel.hidden && cropping) exitCrop(true); }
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
          view.zoom = 1; view.panX = 0; view.panY = 0;
          ["bright", "contrast", "sat", "warm", "hue", "sharp"].forEach(syncSlider);
          syncToggles();
          schedule();
        }
        else if (act === "save") {
          b.disabled = true;
          const label = b.textContent;
          b.textContent = "Saving…";
          try {
            if (cropping) exitCrop(true);
            const png = opts.keepPng || s.invert || s.crop || s.rot;
            const type = png ? "image/png" : "image/jpeg";
            const blob = await exportBlob(img, s, type, 0.92);
            await opts.onSave(blob, png ? "png" : "jpg", type);
          } catch (err) { msg.hidden = false; msg.textContent = "Export failed: " + err.message; }
          b.disabled = false;
          b.textContent = label;
        }
        return;
      }
      const tab = e.target.closest(".pe-tab");
      if (tab) { selectTab(tab.dataset.tab); return; }
      const tog = e.target.closest("[data-toggle]");
      if (tog) { const k = tog.dataset.toggle; s[k] = !s[k]; syncToggles(); schedule(); return; }
      const pre = e.target.closest("[data-preset]");
      if (pre) {
        const presets = {
          vivid: { sat: 140, contrast: 112, bright: 102, warm: 8, sharp: 20 },
          soft: { sat: 90, contrast: 92, bright: 106, warm: 12, sharp: 0 },
          dramatic: { sat: 110, contrast: 135, bright: 96, warm: -8, sharp: 35 },
          cool: { sat: 105, contrast: 105, bright: 100, warm: -35, hue: 0, sharp: 10 },
          golden: { sat: 118, contrast: 106, bright: 104, warm: 40, sharp: 10 },
        }[pre.dataset.preset];
        Object.assign(s, { gray: false, sepia: false, invert: false }, presets || {});
        ["bright", "contrast", "sat", "warm", "hue", "sharp"].forEach(syncSlider);
        syncToggles();
        schedule();
        return;
      }
      const asp = e.target.closest("[data-aspect]");
      if (asp) {
        aspect = asp.dataset.aspect === "free" ? 0 : parseFloat(asp.dataset.aspect);
        container.querySelectorAll("[data-aspect]").forEach((a) => a.classList.toggle("on", a === asp));
        if (aspect && cropping && s.crop) {
          const b = displayBox();
          const target = aspect / (b.dispW / b.dispH); // normalized w/h
          let w = Math.min(1, s.crop.w, s.crop.h * target), h = clamp(w / target, 0.05, 1);
          w = clamp(h * target, 0.05, 1);
          s.crop = { x: clamp(s.crop.x + (s.crop.w - w) / 2, 0, 1 - w), y: clamp(s.crop.y + (s.crop.h - h) / 2, 0, 1 - h), w, h };
          positionCropBox();
        }
        return;
      }
    });

    function selectTab(name) {
      container.querySelectorAll(".pe-tab").forEach((t) => { const on = t.dataset.tab === name; t.classList.toggle("on", on); t.setAttribute("aria-selected", String(on)); });
      container.querySelectorAll(".pe-pane").forEach((p) => { p.hidden = p.dataset.pane !== name; });
      if (name === "crop") enterCrop(); else if (cropping) exitCrop(true);
    }

    container.addEventListener("input", (e) => {
      const r = e.target.closest("input[type=range][data-k]");
      if (!r) return;
      const k = r.dataset.k;
      s[k] = +r.value;
      const o = container.querySelector('[data-o="' + k + '"]');
      if (o) o.textContent = r.value + (o.dataset.unit || "");
      if (cropping) drawCropPreview(); else schedule();
    });

    const onFs = () => { if (cropping) drawCropPreview(); else schedule(); };
    document.addEventListener("fullscreenchange", onFs);
    document.addEventListener("webkitfullscreenchange", onFs);
    const ro = new ResizeObserver(() => { if (cropping) drawCropPreview(); else schedule(); });
    ro.observe(stage);

    return {
      destroy() { ro.disconnect(); document.removeEventListener("fullscreenchange", onFs); document.removeEventListener("webkitfullscreenchange", onFs); },
      getState: () => Object.assign({}, s),
      exportBlob: (type, q) => exportBlob(img, s, type, q),
    };
  }

  window.PhotoEditor = { mount, exportBlob, DEFAULTS };
})();
