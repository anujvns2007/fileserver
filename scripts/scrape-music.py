#!/usr/bin/env python3
"""Build assets/reels-music.json from public archive.org collections.

Pulls metadata for a curated list of archive.org items (Hindi film music from
the "Best of ... Bollywood Songs" series, the Public Domain / CC0 Popular Jazz
Archive collections, and the CC BY Bhojpuri collection), keeps only
high-quality MP3s (>= 256 kbps estimated, 45..600 s, <= 25 MB), dedupes, and
writes the bundled catalogue. Every entry keeps its license and source page.

Usage: python3 scripts/scrape-music.py [--out assets/reels-music.json]
Requires network access to archive.org. Idempotent: re-run to refresh.
"""
import argparse
import concurrent.futures
import json
import os
import re
import sys
import time
import urllib.parse
import urllib.request

UA = "PhotoSync/0.1 (https://github.com/anujvns2007/fileserver)"
MIN_KBPS = 256.0
MAX_BYTES = 15 * 1024 * 1024
MIN_SECS = 45.0
MAX_SECS = 600.0

# --- sources -----------------------------------------------------------------
# Hindi film songs: the "Best of ... Bollywood Songs" archive.org series
# (uploader sangeetwala@gmail.com, marked Public Domain Mark).
HINDI_UPLOADER = "sangeetwala@gmail.com"
# English: Popular Jazz Archive collections marked Public Domain / PD Mark / CC0
ENGLISH_UPLOADER = "irenedelroy78@gmail.com"
# Bhojpuri: CC BY 4.0 collection (plus CC BY-NC-ND tracks kept out: no NC/ND in
# the catalogue so downloaded tracks stay reusable).
BHOJPURI_ITEMS = [
    "a-raja-ji-baja-baji-ki-na-baji-super-hit-song-baja-baji-ki-na-baji-2023-mp-3-320-k",
]
# Original bundled open-licensed tracks kept only when they meet the quality
# bar (estimated bitrate of the cached file, from afinfo/archive.org metadata).
ORIGINAL_KEEP_QUALITY = {
    "en-doze-jazz-guys": "320 kbps MP3",
}

TAG_WORDS = [
    ("devotional", r"\b(bhajan|aarti|chalisa|kirtan|stuti|mantra|shiv|krishna|ram|hanuman|ganesh|devi|maiya|mata|puja|vrat)\b"),
    ("romantic", r"\b(pyaar|pyar|ishq|love|mohabbat|dil|jaan|sanam|sajna|sajaniya|piya|dilbar|hamdam)\b"),
    ("party", r"\b(dj|remix|dance|party|club|mix|jhankar|disco|bhangra)\b"),
    ("sad", r"\b(sad|bewafa|judai|gham|dukh|roke|ansu|tanhai|alone)\b"),
    ("devotional", r"\b(allah|maula|khuda|sai|shyam|radhe|vrindavan|mathura)\b"),
]


def fetch_json(url, timeout=60, tries=3):
    for attempt in range(tries):
        try:
            req = urllib.request.Request(url, headers={"User-Agent": UA})
            with urllib.request.urlopen(req, timeout=timeout) as resp:
                return json.loads(resp.read())
        except Exception:
            if attempt == tries - 1:
                return None
            time.sleep(1.5 * (attempt + 1))
    return None


def clean(s):
    return re.sub(r"\s+", " ", (s or "").replace("\u00a0", " ")).strip()


def good_str(s):
    if isinstance(s, (list, tuple)):
        s = s[0] if s else ""
    s = clean(s)
    if s.lower() in ("", "none", "null", "artist", "album", "unknown", "various", "various artists"):
        return ""
    return s


def parse_length(v):
    if v is None:
        return 0.0
    s = str(v).strip()
    if ":" in s:
        try:
            parts = [float(x) for x in s.split(":")]
        except ValueError:
            return 0.0
        if len(parts) == 2:
            return parts[0] * 60 + parts[1]
        if len(parts) == 3:
            return parts[0] * 3600 + parts[1] * 60 + parts[2]
        return 0.0
    try:
        return float(s)
    except ValueError:
        return 0.0


def slugify(s):
    s = clean(s).lower()
    s = re.sub(r"[^a-z0-9]+", "-", s).strip("-")
    return s[:60].rstrip("-") or "track"


def search_items(query, rows=100):
    params = [
        ("q", query),
        ("rows", str(rows)),
        ("output", "json"),
        ("sort[]", "downloads desc"),
        ("fl[]", "identifier"),
        ("fl[]", "downloads"),
        ("fl[]", "week"),
    ]
    d = fetch_json("https://archive.org/advancedsearch.php?" + urllib.parse.urlencode(params))
    if not d:
        return []
    return [
        {
            "identifier": x["identifier"],
            "downloads": x.get("downloads") or 0,
            "week": x.get("week") or 0,
        }
        for x in d.get("response", {}).get("docs", [])
    ]


def item_popularity(info):
    """Baseline popularity from the archive.org item's download stats."""
    dl = int(info.get("downloads") or 0)
    week = int(info.get("week") or 0)
    return dl + week * 20


def load_meta(item):
    return fetch_json(f"https://archive.org/metadata/{item}", timeout=90)


def file_url(item, name):
    return f"https://archive.org/download/{urllib.parse.quote(item)}/{urllib.parse.quote(name)}"


def is_hq(size, length):
    if length < MIN_SECS or length > MAX_SECS:
        return False
    if size <= 0 or size > MAX_BYTES:
        return False
    return size * 8 / length / 1000 >= MIN_KBPS


def derive_tags(text, lang):
    low = text.lower()
    tags = [lang]
    for tag, rx in TAG_WORDS:
        if re.search(rx, low) and tag not in tags:
            tags.append(tag)
    return tags


YEAR_RE = re.compile(r"\(\s*(\d{4})\s*\)")
NUM_RE = re.compile(r"^\d{1,3}\s*[-._]?\s*$")


def year_of(item, name):
    m = YEAR_RE.search(name)
    if m:
        return int(m.group(1))
    m = re.search(r"best-of-(\d{4})", item)
    if m:
        return int(m.group(1))
    if item.startswith("best-of-90s"):
        return 1990
    return None


def strip_track_no(s):
    return re.sub(r"^\d{1,3}\s*[-._]\s*", "", s.strip()).strip()


def item_family(item):
    """Which filename convention a collection uses."""
    if item.startswith("best-of-90s") or item.startswith("best-of-alka") or item.startswith("best-of-lata"):
        return "title-first"
    if item.startswith("best-of-pop-songs") or item.startswith("best-of-bollywood-dance"):
        return "artist-first"
    return "film"


def parse_hindi_file(item, f):
    """Return (title, artist, album, year) from tags + per-collection filename conventions."""
    name = f["name"]
    stem = clean(re.sub(r"\.mp3$", "", name, flags=re.I).replace("_", " "))
    t = good_str(f.get("title"))
    a = good_str(f.get("artist"))
    al = good_str(f.get("album"))
    if t.lower().startswith("track-") or t.lower() in ("track", "audio track"):
        t = ""
    parts = [p.strip() for p in re.split(r"\s+-\s+", stem) if p.strip()]
    fam = item_family(item)
    has_year = bool(parts) and bool(YEAR_RE.search(parts[0]))

    # --- "Movie (Year) - NN - Title [- Artist]" and "Movie (Year) - Artist - NN - Title"
    if has_year and len(parts) >= 2:
        album = parts[0]
        rest = parts[1:]
        title = t
        artist = a
        if len(rest) >= 2 and (NUM_RE.match(rest[0]) or NUM_RE.match(rest[-1])):
            # numeric track marker present: the non-numeric parts are title/artist
            nums = [i for i, p in enumerate(rest) if NUM_RE.match(p)]
            others = [p for i, p in enumerate(rest) if i not in nums and p]
            if len(others) >= 2:
                artist = artist or clean(others[0])
                title = title or clean(others[-1])
            elif others:
                title = title or clean(others[-1])
        elif len(rest) >= 1:
            title = title or strip_track_no(clean(rest[-1]))
            if len(rest) >= 2 and not a:
                artist = clean(rest[0])
        title = strip_track_no(title)
        return title or stem, artist, al or album, year_of(item, name)

    # --- artist-first: "Artist - Album - NN - Title" (pop-songs, dance)
    if fam == "artist-first":
        nums = [i for i, p in enumerate(parts) if NUM_RE.match(p)]
        if nums:
            i = nums[0]
            artist = a or (clean(parts[0]) if i >= 1 else "")
            album = al or (clean(parts[1]) if i >= 2 else "")
            title = t or strip_track_no(clean(parts[-1]))
            return title or stem, artist, album, year_of(item, name)
        if len(parts) >= 3:
            return (t or strip_track_no(parts[2])), (a or clean(parts[0])), (al or clean(parts[1])), None
        if len(parts) == 2:
            return (t or parts[1]), (a or parts[0]), al, None
        return (t or stem), a, al, None

    # --- title-first: "Title - Artist - Film" (90s, Alka, Lata)
    if fam == "title-first":
        if len(parts) >= 2 and re.match(r"^\(.+\)$", parts[1]):
            # "Title - (Male) - Artist - Film"
            title = (t or parts[0]) + " " + parts[1]
            artist = a if a and a not in (parts[-1],) else (clean(parts[2]) if len(parts) > 2 else "")
            album = clean(parts[3]) if len(parts) > 3 else al
            return title, artist, album, year_of(item, name)
        if len(parts) >= 3:
            title = t or strip_track_no(parts[0])
            film = clean(parts[2])
            artist = clean(parts[1])
            # tags sometimes hold the film name (or a label like "[DDR]") as artist:
            # the filename's middle part is the performer list.
            if not artist or artist == film or re.match(r"^\[.*\]$", artist):
                artist = clean(parts[1])
            return title or stem, artist, al or film, year_of(item, name)
        if len(parts) == 2:
            return (t or parts[0]), (a or clean(parts[1])), al, None
        return (t or stem), a, al, None

    # --- film collections: "Film - NN - Title" (2000-2005, or no-year film names)
    nums = [i for i, p in enumerate(parts) if NUM_RE.match(p)]
    if nums:
        i = nums[0]
        album = al or (clean(parts[0]) if i >= 1 else "")
        title = t or strip_track_no(clean(parts[-1]))
        artist = a
        if len(parts) > 2 and i == 1 and len(parts) == 4 and not artist:
            cand = clean(parts[-1])
            if cand.lower() != title.lower():
                artist = cand
        return title or stem, artist, album, year_of(item, name)
    if len(parts) >= 3:
        return (t or parts[0]), (a or clean(parts[1])), (al or clean(parts[2])), year_of(item, name)
    if len(parts) == 2:
        return (t or parts[0]), (a or clean(parts[1])), al or clean(parts[0]), year_of(item, name)
    return (t or stem), a, al, year_of(item, name)


def artist_from_item_title(title):
    """'Paul Whiteman 1920-1935 Collection Part One (COMPLETE)' -> 'Paul Whiteman'."""
    t = clean(title)
    t = re.sub(r"\s*\(COMPLETE\)\s*$", "", t, flags=re.I)
    t = re.sub(r"\s+\d{4}\s*-\s*\d{4}.*$", "", t)
    t = re.sub(r"\s+Collection\b.*$", "", t)
    t = re.sub(r"\s*\(.*?\)\s*$", "", t)
    return t.strip(" -,;")


def clean_english_title(title):
    t = clean(title)
    t = re.sub(r"\s+(?:19|20)\d{2}$", "", t).strip()
    return t


def collect_hindi():
    items = search_items(f'uploader:"{HINDI_UPLOADER}" AND mediatype:audio', 100)
    items = [x for x in items if x["identifier"].startswith("best-of-") and not x["identifier"].startswith("hindi-remix")]
    print(f"hindi items: {len(items)}", file=sys.stderr)
    with concurrent.futures.ThreadPoolExecutor(max_workers=6) as ex:
        metas = dict(zip([x["identifier"] for x in items], ex.map(load_meta, [x["identifier"] for x in items])))
    out = []
    for info in items:
        item = info["identifier"]
        pop = item_popularity(info)
        m = metas.get(item)
        if not m:
            print(f"  skip {item}: metadata unavailable", file=sys.stderr)
            continue
        md = m.get("metadata", {})
        lic = md.get("licenseurl") or ""
        lic_short = "Public Domain Mark 1.0" if "mark/1.0" in lic else ("CC0 1.0" if "zero" in lic else "Public Domain")
        files = [f for f in m.get("files", []) if f.get("name", "").lower().endswith(".mp3")]
        added = 0
        for f in files:
            try:
                size = int(f.get("size") or 0)
            except (TypeError, ValueError):
                continue
            length = parse_length(f.get("length"))
            if not is_hq(size, length):
                continue
            title, artist, album, year = parse_hindi_file(item, f)
            if not title:
                continue
            out.append({
                "title": title,
                "artist": artist,
                "album": album,
                "year": year,
                "license": lic_short,
                "url": file_url(item, f["name"]),
                "duration": round(length),
                "kbps": round(size * 8 / length / 1000),
                "lang": "hindi",
                "popularity": pop,
                "source_page": f"https://archive.org/details/{item}",
                "item": item,
                "_md5": f.get("md5", ""),
            })
            added += 1
        print(f"  {item}: {added} hq", file=sys.stderr)
    return out


def collect_english():
    items = search_items(
        f'uploader:"{ENGLISH_UPLOADER}" AND mediatype:audio AND licenseurl:(*publicdomain* OR *creativecommons*)', 100
    )
    print(f"english items: {len(items)}", file=sys.stderr)
    with concurrent.futures.ThreadPoolExecutor(max_workers=6) as ex:
        metas = dict(zip([x["identifier"] for x in items], ex.map(load_meta, [x["identifier"] for x in items])))
    out = []
    for info in items:
        item = info["identifier"]
        pop = item_popularity(info)
        m = metas.get(item)
        if not m:
            continue
        md = m.get("metadata", {})
        lic = md.get("licenseurl") or ""
        if not any(x in lic for x in ("publicdomain", "zero", "/by/")):
            continue  # skip NC/ND so downloaded tracks stay reusable
        lic_short = "CC0 1.0" if "zero" in lic else ("Public Domain Mark 1.0" if "mark/1.0" in lic else "Public Domain")
        item_artist = artist_from_item_title(md.get("title") or "") or good_str(md.get("creator")) or "Various Artists"
        files = [f for f in m.get("files", []) if f.get("name", "").lower().endswith(".mp3")]
        added = 0
        for f in files:
            try:
                size = int(f.get("size") or 0)
            except (TypeError, ValueError):
                continue
            length = parse_length(f.get("length"))
            if not is_hq(size, length):
                continue
            ftitle = good_str(f.get("title"))
            artist = good_str(f.get("artist")) or good_str(f.get("creator"))
            if not ftitle:
                stem = clean(re.sub(r"\.mp3$", "", f["name"], flags=re.I).replace("_", " "))
                mt = re.match(r"^(.+?)\s+((?:19|20)\d{2})\s*(.*)$", stem)
                if mt:
                    ftitle = clean(mt.group(1))
                    rest = clean(mt.group(3))
                    rest = re.sub(r"\s*(?:-|/|\().*$", "", rest).strip()
                    artist = good_str(rest) or artist
                else:
                    ftitle = stem
            ftitle = clean_english_title(ftitle)
            if not ftitle:
                continue
            # the archive uploader is the collector, not the performer
            if not artist or "Popular Jazz Archive" in artist:
                artist = item_artist if item_artist and item_artist != "The Popular Jazz Archive" else good_str(md.get("creator"))
            if not artist or "Popular Jazz Archive" in artist:
                artist = "Various Artists"
            out.append({
                "title": ftitle,
                "artist": artist,
                "album": good_str(f.get("album")),
                "year": year_of(item, f["name"]),
                "license": lic_short,
                "url": file_url(item, f["name"]),
                "duration": round(length),
                "kbps": round(size * 8 / length / 1000),
                "lang": "english",
                "popularity": pop,
                "source_page": f"https://archive.org/details/{item}",
                "item": item,
                "_md5": f.get("md5", ""),
            })
            added += 1
        if added:
            print(f"  {item}: {added} hq", file=sys.stderr)
    return out


def collect_bhojpuri():
    out = []
    for item in BHOJPURI_ITEMS:
        m = load_meta(item)
        if not m:
            print(f"  skip {item}: metadata unavailable", file=sys.stderr)
            continue
        md = m.get("metadata", {})
        lic = md.get("licenseurl") or ""
        lic_short = "CC BY 4.0" if "/by/4" in lic else ("CC0 1.0" if "zero" in lic else "Public Domain")
        files = [f for f in m.get("files", []) if f.get("name", "").lower().endswith(".mp3")]
        added = 0
        for f in files:
            try:
                size = int(f.get("size") or 0)
            except (TypeError, ValueError):
                continue
            length = parse_length(f.get("length"))
            if not is_hq(size, length):
                continue
            t = good_str(f.get("title"))
            if not t:
                stem = clean(re.sub(r"\.mp3$", "", f["name"], flags=re.I).replace("_", " "))
                t = re.sub(r"\s+", " ", re.sub(r"^(HD\s*VIDEO|_?Video|VIDEO|#Video)\s*", "", stem, flags=re.I)).strip() or stem
            artist = good_str(f.get("artist")) or "Bhojpuri Hits"
            out.append({
                "title": t,
                "artist": artist,
                "album": good_str(f.get("album")),
                "year": None,
                "license": lic_short,
                "url": file_url(item, f["name"]),
                "duration": round(length),
                "kbps": round(size * 8 / length / 1000),
                "lang": "bhojpuri",
                "popularity": 500,
                "source_page": f"https://archive.org/details/{item}",
                "item": item,
                "_md5": f.get("md5", ""),
            })
            added += 1
        print(f"  {item}: {added} hq", file=sys.stderr)
    return out


def dedupe(rows):
    seen_md5 = set()
    seen_key = set()
    out = []
    for r in rows:
        md5 = r.get("_md5") or ""
        key = (
            re.sub(r"[^a-z0-9]+", " ", (r["title"] + " " + r["artist"] + " " + (r.get("album") or "")).lower()).strip(),
            r["duration"] // 3,
        )
        if (md5 and md5 in seen_md5) or key in seen_key:
            continue
        if md5:
            seen_md5.add(md5)
        seen_key.add(key)
        out.append(r)
    return out


def finalize(rows):
    """Assign stable ids and pretty tags; strip scraper-internal fields."""
    ids = set()
    out = []
    for r in rows:
        base = r["lang"][:2] + "-" + slugify(r["title"] + "-" + (r.get("artist") or ""))
        tid = base
        n = 2
        while tid in ids:
            tid = f"{base}-{n}"
            n += 1
        ids.add(tid)
        text = " ".join([r["title"], r.get("artist") or "", r.get("album") or ""])
        item = {
            "id": tid,
            "title": r["title"],
            "artist": r["artist"] or "Various Artists",
            "license": r["license"],
            "url": r["url"],
            "duration": r["duration"],
            "lang": r["lang"],
            "tags": derive_tags(text, r["lang"]),
            "quality": f"{r['kbps']} kbps MP3",
            "popularity": int(r.get("popularity") or 0),
        }
        if r.get("album"):
            item["album"] = r["album"]
        if r.get("source_page"):
            item["source_page"] = r["source_page"]
        out.append(item)
    return out


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--out", default=os.path.join(os.path.dirname(__file__), "..", "assets", "reels-music.json"))
    ap.add_argument("--skip-hindi", action="store_true")
    ap.add_argument("--skip-english", action="store_true")
    ap.add_argument("--skip-bhojpuri", action="store_true")
    args = ap.parse_args()
    rows = []
    if not args.skip_hindi:
        rows += collect_hindi()
    if not args.skip_english:
        rows += collect_english()
    if not args.skip_bhojpuri:
        rows += collect_bhojpuri()
    rows = dedupe(rows)
    tracks = finalize(rows)
    existing = []
    for cand in (args.out, os.path.join(os.path.dirname(__file__), "..", "assets", "reels-music.json")):
        if os.path.exists(cand):
            try:
                existing = json.load(open(cand)).get("tracks", [])
                break
            except Exception:
                continue
    # keep the original open-licensed tracks that meet the quality bar (stable ids)
    urls = {t["url"] for t in tracks}
    kept = []
    for t in existing:
        q = ORIGINAL_KEEP_QUALITY.get(t.get("id", ""))
        if q and t.get("url") not in urls:
            t = dict(t)
            t["quality"] = q
            kept.append(t)
    final = kept + tracks
    note = (
        "Bundled music catalogue (high-quality MP3s, >= 256 kbps). Hindi film hits from the "
        "archive.org 'Best of ... Bollywood Songs' series (Public Domain Mark); English popular/jazz "
        "recordings from the Popular Jazz Archive collections (public domain / CC0); Bhojpuri hits "
        "from the CC BY 4.0 collection; plus the original open-licensed Hindi/Bhojpuri/English tracks. "
        "Tracks are downloaded server-side once on first play and cached in <dest>/reels/audio/. "
        "Regenerate with scripts/scrape-music.py; add your own catalogue URLs in desktop "
        "Settings -> Reels & music. Entries with an empty url are skipped."
    )
    doc = {
        "note": note,
        "generated_by": "scripts/scrape-music.py",
        "updated_at": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
        "min_kbps": int(MIN_KBPS),
        "tracks": final,
    }
    os.makedirs(os.path.dirname(os.path.abspath(args.out)), exist_ok=True)
    tmp = args.out + ".tmp"
    with open(tmp, "w") as fh:
        json.dump(doc, fh, ensure_ascii=False, separators=(",", ":"))
        fh.write("\n")
    os.replace(tmp, args.out)
    by_lang = {}
    for t in final:
        by_lang[t.get("lang", "?")] = by_lang.get(t.get("lang", "?"), 0) + 1
    print(f"wrote {len(final)} tracks -> {args.out} ({by_lang})", file=sys.stderr)


if __name__ == "__main__":
    main()
