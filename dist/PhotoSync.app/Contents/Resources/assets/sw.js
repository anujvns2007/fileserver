// Photo Sync service worker: app-shell cache, offline fallback, and the Android
// share target (POST /share → files parked in IndexedDB → redirect to /?shared=1).
const VERSION = "v7";
const CACHE = "ps-shell-" + VERSION;
const SHELL = [
  "/",
  "/favicon.svg",
  "/icon-192.png",
  "/icon-512.png",
  "/apple-touch-icon.png",
  "/photo-editor.js?v=5",
  "/manifest.webmanifest",
];
const SHARE_DB = "photosync-share";
const SHARE_STORE = "files";
const SHARE_LIMIT = 200 * 1024 * 1024;

self.addEventListener("install", (event) => {
  event.waitUntil(
    caches.open(CACHE).then((cache) => cache.addAll(SHELL)).then(() => self.skipWaiting())
  );
});

self.addEventListener("activate", (event) => {
  event.waitUntil(
    caches.keys()
      .then((keys) => Promise.all(keys.filter((k) => k.startsWith("ps-shell-") && k !== CACHE).map((k) => caches.delete(k))))
      .then(() => self.clients.claim())
  );
});

function isApi(url) {
  return url.pathname.startsWith("/api/") || url.pathname.startsWith("/fs.Files/");
}

self.addEventListener("fetch", (event) => {
  const req = event.request;
  const url = new URL(req.url);
  if (url.origin !== self.location.origin) return;

  if (req.method === "POST" && url.pathname === "/share") {
    event.respondWith(handleShare(req));
    return;
  }
  if (req.method !== "GET") return;

  // Never cache API / gRPC traffic: the app decides what to show when offline.
  if (isApi(url)) {
    event.respondWith(fetch(req));
    return;
  }

  // Navigations: network first so a new deploy is picked up; cached shell offline.
  if (req.mode === "navigate") {
    event.respondWith(
      fetch(req).catch(() => caches.match("/").then((r) => r || new Response("Offline", { status: 503, headers: { "content-type": "text/plain" } })))
    );
    return;
  }

  // Static shell assets: network first (so a new deploy is picked up at once),
  // falling back to the cached copy offline.
  event.respondWith(
    fetch(req).then((res) => {
      if (res && res.ok) {
        const copy = res.clone();
        caches.open(CACHE).then((c) => c.put(req, copy)).catch(() => {});
      }
      return res;
    }).catch(() => caches.match(req).then((hit) => hit || new Response("", { status: 504 })))
  );
});

function openDb() {
  return new Promise((resolve, reject) => {
    const r = indexedDB.open(SHARE_DB, 1);
    r.onupgradeneeded = () => {
      const db = r.result;
      if (!db.objectStoreNames.contains(SHARE_STORE)) db.createObjectStore(SHARE_STORE, { keyPath: "id", autoIncrement: true });
    };
    r.onsuccess = () => resolve(r.result);
    r.onerror = () => reject(r.error);
  });
}

async function parkShared(files, skipped) {
  const db = await openDb();
  await new Promise((resolve, reject) => {
    const tx = db.transaction(SHARE_STORE, "readwrite");
    const st = tx.objectStore(SHARE_STORE);
    for (const f of files) {
      st.add({ name: f.name || "shared", type: f.type || "application/octet-stream", size: f.size, blob: f, time: Date.now() });
    }
    if (skipped > 0) st.add({ meta: "skipped", skipped, time: Date.now() });
    tx.oncomplete = () => resolve();
    tx.onerror = () => reject(tx.error);
  });
  db.close();
}

async function handleShare(req) {
  try {
    const fd = await req.formData();
    const all = fd.getAll("files").filter((f) => typeof f === "object" && f && typeof f.size === "number");
    const keep = [];
    let skipped = 0;
    for (const f of all) {
      if (f.size > SHARE_LIMIT) { skipped++; continue; }
      keep.push(f);
    }
    if (keep.length || skipped) await parkShared(keep, skipped);
    return Response.redirect("/?shared=1", 303);
  } catch (e) {
    return Response.redirect("/?share_unsupported=1", 303);
  }
}
