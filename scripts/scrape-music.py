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

# Modern hit collections (2010s-2020s Bollywood / English hits): archive.org items
# uploaded as personal music libraries. Each folder maps to a mood/language tag.
MODERN_ITEMS = {
    "non-stop-party-jukebox-2024": {
        "Arijit": "hindi", "Mood-off": "hindi", "Old-Songs": "hindi", "Party": "hindi",
        "Mashup-Songs": "hindi", "Punjabi-Songs": "punjabi", "Love-Songs": "hindi",
        "English-Songs": "english", "Devotional": "devotional", "Chill": "hindi",
    },
    "DownloadBollywoodSongs_201603": "hindi",
    "Songs.PK03EkVillainZaroorat": "hindi",
    "2018HindiSongs": "hindi",
}
# Popularity tiers: archive.org download counts are per-item, so a large 1920s
# jazz archive (90k+ downloads) would otherwise outrank every modern hit.
# Tier bases keep modern hits on top and let the plays boost (+1000) matter.
POP_RECENT = 70_000
POP_MODERN = 50_000
POP_HINDI = 30_000
POP_ENGLISH = 8_000
POP_BHOJPURI = 5_000

# 2025-2027 releases (newest first): Bollywood soundtracks and singles uploaded
# to archive.org as personal music libraries. `lang` per item; every track gets
# the `recent` tag so the player can show a "New releases" shelf.
RECENT_ITEMS = {
    "dhurandhar_202605": "hindi",
    "dhurandhar-the-revenge-soundtrack": "hindi",
    "saiyaara-title-track-saiyaara-2025-320-kbps": "hindi",
    "dhun-saiyaara-320-kbps": "hindi",
    "gehra-hua-mp-3-320-k": "hindi",
    "pardesiya-param-sundari-2025-320-kbps": "hindi",
    "duniya-alag-dhadak-2-siddhant-c-triptii-dimri-arijit-singh-shreyas-p-siddharth-garima-mp-3-320-k": "hindi",
    "peekaboo_202612": "hindi",
    "arz-kiya-hai_202612": "hindi",
    "city-dreams-official-visuals-navaan-sandhu-jay-b-singh-new-punjabi-songs-2026": "punjabi",
    "check-in-navaan-sandhu-rxtro-sky-digital-latest-punjabi-songs-new-punjabi-song-2024": "punjabi",
    "kangna-dr-zeus-master-rakesh-audio-unda-da-influence-punjabi-song": "punjabi",
    "kangna-tera-ni-song-lyrics-long-mare-lashkare-song-lyrics-abeer-arora": "punjabi",
}

# YouTube upload-title noise: "| T-Series", "Full Video Song", "(Lyrics)", "4K" ...
_TITLE_NOISE_RE = re.compile(
    r"\s*(?:\||\b(?:full\s+video(?:\s+song)?|video\s+song|official\s+video|official\s+audio|"
    r"lyrical|lyrics?|audio\s+song|full\s+song|song|video|4k|hd|remastered(?:\s+\d{4})?|"
    r"with\s+lyrics|visualizer|title\s+track)\b|\[[^\]]*\]|\([^)]*\))\s*",
    re.IGNORECASE,
)
_UPLOADER_RE = re.compile(
    r"\b(?:7clouds|taj\s+tracks|vibe\s+music|awelyrics|aqua\s+lyrics|superblyrics|"
    r"syr?ebralvibes|pillow|t-series|sony\s*music(?:\s+india)?|zee\s+music(?:\s+company)?|"
    r"yrf|tips\s+official|universal\s+music\s+india|saregama\s+music|ishtar\s+music|"
    r"dm\s*-\s*desi\s+melodies|indie\s+music\s+label|the\s*vibe\s+guide|"
    r"the\s*machinima\s*music|sleepy\s*cat|rachel\s*gardner|song\s+lyrics\s+hd)\b",
    re.IGNORECASE,
)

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


_NOISE_WORDS_RE = re.compile(
    r"\b(?:full\s+video(?:\s+song)?|video\s+song|official\s+video|official\s+audio|"
    r"lyrical|lyrics?|audio\s+song|full\s+song|song|video|4k|hd|remastered(?:\s+\d{4})?|"
    r"with\s+lyrics|visualizer|title\s+track|subtitled|letra|video\s+with\s+lyrics|lyric|"
    r"top\s+20|most\s+viewed|new|latest|hit|hits|version|reprise|unplugged|official)\b",
    re.IGNORECASE,
)
_UPLOADER_HINTS = (
    "7clouds", "lyrics", "lyric", "music", "official", "records", "sound", "vibes",
    "playlist", "channel", "vevo", "clip", "status", "edit", "remix", "lofi", "beat",
)
_WEB_RIP_RE = re.compile(
    r"(?:@\s*)?(?:mp3hungama|downloadming|pagalworld|pagalnew|songs\.pk|songspk|djmaza|wapking|djwaleybabu|"
    r"djpunjab|riskyjatt|pendujatt|fun2desi|songsdl|mp3song|mymp3song|djmazainfo|songspk\.me|mp3\.ru|songspk\.name|"
    r"\.info|\.se|\.la|\.fm|mp3_320k|320kbps|320k|256kbps|128kbps)"
    r"\s*[\w.-]*\.?(?:com|net|info|se|la|fm|in|me|sx|name)?",
    re.IGNORECASE,
)
_UPLOADERS = {
    "7clouds", "taj tracks", "vibe music", "awelyrics", "aqua lyrics", "superblyrics",
    "pillow", "t-series", "sony music india", "sony music", "zee music company",
    "yrf", "tips official", "universal music india", "saregama music", "ishtar music",
    "dm - desi melodies", "indie music label", "the vibe guide", "the machinima music",
    "sleepy cat", "rachel gardner", "song lyrics hd", "vibe lyrics", "lyric top songs",
    "music tainment tv", "escape lyrics", "taz network", "jiana music", "young pilgrim music",
    "unique vibes", "lit lyrics", "hype music", "rap samurai", "the sound spot",
    "t-series bollywood classics", "ishtar punjabi", "bollywood classics", "various artists",
}
# Popular singers used to recover the artist from YouTube upload titles.
_SINGERS = [
    "Arijit Singh", "Shreya Ghoshal", "Sonu Nigam", "Udit Narayan", "Kumar Sanu", "Alka Yagnik",
    "Lata Mangeshkar", "Kishore Kumar", "Mohammed Rafi", "Asha Bhosle", "Hemant Kumar",
    "Sunidhi Chauhan", "Kavita Krishnamurthy", "Anuradha Paudwal", "Sadhana Sargam", "Abhijeet",
    "K. K.", "KK", "Mohit Chauhan", "Atif Aslam", "Rahat Fateh Ali Khan", "Jubin Nautiyal",
    "B Praak", "Neha Kakkar", "Badshah", "Mika Singh", "Guru Randhawa", "Diljit Dosanjh",
    "Harrdy Sandhu", "Daler Mehndi", "Yo Yo Honey Singh", "Honey Singh", "Tony Kakkar",
    "Darshan Raval", "Armaan Malik", "Amaal Mallik", "Vishal Mishra", "Palak Muchhal",
    "Shilpa Rao", "Rekha Bhardwaj", "Jagjit Singh", "Manna Dey", "Talat Mahmood",
    "Shamshad Begum", "Sukhwinder Singh", "Mamta Sharma", "Tulsi Kumar", "Asees Kaur",
    "Pritam", "Amit Trivedi", "Sachin-Jigar", "Ajay-Atul", "Mithoon", "Tanishk Bagchi",
    "Shreya", "Sonu", "Shaan", "Kailash Kher", "Kavita", "Alka", "Udit", "Asha", "Lata", "Kishore",
    "Abhijit", "Sadhana", "Arijit", "Neha", "Badshah", "Vilen", "Asim Azhar", "Momina Mustehsan",
    "Arjun Kanungo", "Gajendra Verma", "Hukam Ali", "Navaan Sandhu", "Karan Aujla",
    "Jasmine Sandlas", "Harkirat Sangha", "Saabi Bhinder", "Faris Shafi", "Dr Zeus",
    "Master Rakesh", "BOHEMIA", "Bohemia", "Wazir Patar", "Nyn Music", "Apeksha Dandekar",
    "Benny Dayal", "Yaatra", "Vivek Singhania", "Nikhil D'Souza", "Damru",
]


def _is_uploader(name):
    n = clean(name or "").lower()
    if not n or re.fullmatch(r"[\W\d_]*", n):
        return True
    if n in _UPLOADERS:
        return True
    for w in ("vevo", "official", "records", "songs", "tracks", "playlist", "channel",
              "classics", "bollywood", "label", "cinema", "entertainment", "studio", "media"):
        if w in n:
            return True
    return any(w in n for w in _UPLOADER_HINTS)


def _clean_title_words(t):
    t = clean(t)
    t = re.sub(r"[\U0001F000-\U0001FAFF\u2600-\u27BF\uFE0F]+", " ", t)  # emoji
    t = _WEB_RIP_RE.sub(" ", t)
    t = re.sub(r"^[\s'\"]+|[\s'\"]+$", "", t)
    t = re.sub(r"\s*\[[^\]]*\]\s*", " ", t)
    t = re.sub(r"\s*\([^)]*\)\s*", " ", t)
    t = clean(_NOISE_WORDS_RE.sub(" ", t))
    t = re.sub(r"^[\s\-–:.,|]+|[\s\-–:.,|]+$", "", t)
    return t


def _clean_text(s):
    """Strip web-rip tags, emoji mojibake and odd symbols from a title/artist string."""
    s = clean(s or "")
    s = _WEB_RIP_RE.sub(" ", s)
    # YouTube titles often carry emoji that arrive as UTF-8 mojibake ("í ¼í¾µ"):
    # drop runs that mix symbol-block chars with letters (never valid names).
    s = re.sub(r"(?:í[\s\x80-\xbf¡-¿]{1,4})+", " ", s)
    s = re.sub(r"[^\x20-\x7E\u0900-\u097F\u00C0-\u024F]", " ", s)
    s = re.sub(r"\s+", " ", s).strip(" ,;|-")
    return s


def _clean_person(s):
    return _clean_text(s)[:60]


def _norm(s):
    return re.sub(r"[^a-z0-9]+", " ", (s or "").lower()).strip()


def _find_singer(*texts):
    for name in _SINGERS:
        rx = re.compile(r"\b" + re.escape(name).replace(r"\ ", r"\s+") + r"\b", re.I)
        for t in texts:
            if t and rx.search(t):
                return name
    return ""


def _singer_in_pipe_title(title):
    """For YouTube-style Hindi upload titles, the singer usually appears in a later
    pipe-separated segment ("Song | Film | Actor | Singer | Composer")."""
    segs = [x.strip() for x in re.split(r"\s*[|｜]\s*", title or "") if x.strip()]
    if len(segs) < 2:
        return ""
    # skip the song title itself (first segment)
    for seg in segs[1:]:
        if re.search(r"\b(ft\.?|feat\.?|featuring|starring|directed|produced|music|lyrics?|label|film|movie|actor|actress)\b", seg, re.I):
            continue
        name = _find_singer(seg)
        if name:
            return name
    return ""


def modern_title_artist(f, folder, lang):
    """Derive clean (title, artist) for YouTube-ripped library tracks."""
    raw_name = f.get("name", "").split("/")[-1]
    stem = clean(re.sub(r"\.mp3$", "", raw_name, flags=re.I).replace("_", " "))
    stem = re.sub(r"^\d{1,3}\s*[-._)\s]\s*", "", stem)
    stem = re.sub(r"^\d{1,2}(?=[A-Za-z\u0900-\u097F])", "", stem)
    stem = re.sub(r"^NA\s*-\s*", "", stem)
    stem = _WEB_RIP_RE.sub(" ", stem)
    stem = re.sub(r"([a-z])([A-Z])", r"\1 \2", stem)  # camelCase web-rip filenames
    stem = re.sub(r"\s{2,}", " ", stem).strip()
    stem = re.sub(r"\s*\[[0-9A-Za-z_-]{8,12}\]\s*$", "", stem).strip()
    # YouTube-style filenames: "Song ｜ Film ｜ Actor ｜ Singer" -> keep the song part
    stem = re.split(r"\s*[|｜]\s*", stem)[0].strip()
    stem = re.sub(r"\s+\d{2,4}\s*(?:kbps|KBPS)?$", "", stem).strip()
    stem = re.sub(r"\s+(?:320|256|128|192|160|256kbps|320kbps|320Kbps|128kbps)\b.*$", "", stem).strip()
    stem = re.sub(r"\s*\([^)]*\)\s*$", "", stem).strip()  # trailing "(Atif)" etc.
    # "badshah-DjWaleyBabu-..." style artist-first noise: drop when repeated words
    if "-" in stem and not re.search(r"\s-\s", stem):
        parts = [x for x in stem.split("-") if x]
        if len(parts) >= 2:
            stem = parts[-1] if len(parts) > 2 else parts[0] + " " + parts[1]
    stem_clean = _clean_title_words(stem)
    tag_title = _clean_text(good_str(f.get("title")) or "")
    tag_artist = _clean_text(good_str(f.get("artist")) or "")
    segments = [p.strip() for p in re.split(r"\s+[-–|｜]\s+", tag_title) if p.strip()]
    cleaned = [_clean_title_words(seg) for seg in segments]
    cleaned = [c for c in cleaned if c]
    stem_n = _norm(stem_clean)
    title = stem_clean
    artist = ""
    # Dedicated artist folders.
    if folder == "Arijit":
        artist = "Arijit Singh"
        title = stem_clean or (cleaned[0] if cleaned else stem)
    elif folder == "Talwiinder":
        artist = "Talwiinder"
        title = stem_clean or stem
    elif lang == "english":
        # Filename "Artist - Song" or a bare song/artist; the title tag usually
        # repeats it as "Artist - Song (Lyrics)" with the channel as artist.
        stem_clean = _clean_title_words(_clean_person(stem)) or stem_clean
        stem_parts = [x.strip() for x in re.split(r"\s+[-–]\s+", stem, maxsplit=1) if x.strip()]
        if len(stem_parts) == 2 and cleaned and len(cleaned) >= 2:
            left, right = (stem_parts[0], stem_parts[1])
            # prefer the cleaned song part from either source
            cand_title = _clean_title_words(right)
            title = cand_title or stem_clean
            artist = _clean_title_words(left)
        elif len(stem_parts) == 2:
            title = _clean_title_words(stem_parts[1]) or stem_clean
            artist = _clean_title_words(stem_parts[0])
        else:
            title = stem_clean
            # tag "Artist - Song" with the stem being one side
            matched = next((i for i, c in enumerate(cleaned) if _norm(c) == stem_n), -1)
            if matched >= 0 and len(cleaned) >= 2:
                other = next((c for i, c in enumerate(cleaned) if i != matched), "")
                if matched == 0 and len(stem_clean.split()) <= 4:
                    # "Avicii" on disk, "Avicii - Wake Me Up" in the title tag
                    title, artist = other, _clean_title_words(segments[0])
                else:
                    artist = other
            elif len(cleaned) >= 2:
                # stem is a prefix/variant of cleaned[0]
                if _norm(cleaned[0]).startswith(stem_n) or stem_n.startswith(_norm(cleaned[0])):
                    artist = cleaned[0] if len(stem_clean.split()) <= 3 else ""
                    title = cleaned[1]
                else:
                    title = cleaned[-1]
                    artist = cleaned[0]
        if not artist or _is_uploader(artist):
            artist = _find_singer(tag_title, tag_artist, stem) or artist
        if (not artist or _is_uploader(artist)) and tag_artist and not _is_uploader(tag_artist):
            artist = clean(tag_artist.split("|")[0])
    else:
        # Hindi: filename stem is the clean song title; look for singers in tags.
        title = stem_clean or (cleaned[0] if cleaned else "")
        if tag_artist and not _is_uploader(tag_artist):
            ta = _clean_person(re.sub(r"\s*[|;].*$", "", tag_artist))
            artist = ta
        if not artist:
            artist = _singer_in_pipe_title(tag_title)
        if not artist:
            artist = _find_singer(tag_title, tag_artist, " ".join(cleaned))
        if not artist:
            artist = _singer_in_pipe_title(tag_title)
        if not artist:
            # "Artist - Song" shape where the left half is a person-like name
            if len(segments) >= 2 and not _is_uploader(segments[0]) and 1 <= len(segments[0].split()) <= 4 and _norm(stem_clean) != _norm(cleaned[0]):
                artist = _clean_title_words(segments[0])
        if not artist and tag_artist and not _is_uploader(tag_artist):
            artist = clean(re.sub(r"\s*[|;].*$", "", tag_artist))
            if _is_uploader(artist):
                artist = ""
    artist = _clean_person(artist)
    if not artist:
        artist = "Various Artists"
    title = _clean_title_words(_clean_person(title)) or clean(stem)
    if not title or len(title) < 2:
        return "", ""
    return title[:80], artist[:60]


_FOREIGN_ARTIST_RE = re.compile(
    r"\b(kanye west|katy perry|the neighbourhood|nirvana|the batman|post malone|selena gomez|"
    r"cardi b|ozuna|flo rida|shakira|will smith|drake|taylor swift|justin bieber|ed sheeran|"
    r"imagine dragons|la casa de papel|money heist|wwe|harleys in hawaii|reflections|"
    r"something in the way|flashing lights|takki taki|my house|hips don't lie|arabian nights|"
    r"prince ali|bella ciao|hey sexy lady)\b",
    re.IGNORECASE,
)


def recent_title_artist(raw_title, raw_artist):
    """Clean a 2025-2027 upload title/artist: pipe-separated YouTube titles keep
    the first segment as the song and recover the singer from the rest."""
    full = _clean_text(raw_title)
    segs = [x.strip() for x in re.split(r"\s*[|｜]\s*", full) if x.strip()]
    title = segs[0] if segs else full
    title = re.sub(r"\s*[-–]\s*(?:from|full|official|lyrical|video|song|lyric)\b.*$", "", title, flags=re.I)
    title = re.sub(r"\s*[-–]\s*From\s+.*$", "", title, flags=re.I)
    title = re.sub(r"\s*[_\- ]+\d{2,4}\s*(?:kbps|k)?\b.*$", "", title, flags=re.I)
    title = _clean_title_words(_clean_person(title)).strip(" -_(")
    if not title:
        title = _clean_title_words(full)
    # singer
    artist = _find_singer(full, raw_artist)
    if not artist:
        a = _clean_text(raw_artist)
        parts = [x.strip() for x in re.split(r"\s*[|｜]\s*", a) if x.strip()]
        keep = []
        for part in parts:
            p = _clean_title_words(part)
            if not p or _is_uploader(p) or _find_singer(p) or len(p) > 40:
                continue
            keep.append(p)
            if len(keep) >= 2:
                break
        if keep:
            artist = ", ".join(keep)
    if not artist:
        # a later pipe segment that is a known singer
        for seg in segs[1:]:
            nm = _find_singer(seg)
            if nm:
                artist = nm
                break
    if not artist or _is_uploader(artist):
        artist = "Various Artists"
    artist = _clean_person(artist)[:60]
    # "Jasmine Sandlas - Feat. Bohemia - Adhi Rati ...": the filename starts with
    # the singer, so the song title is a later dash/pipe segment.
    if _norm(title) == _norm(artist) or _norm(title) == _norm(artist.split(",")[0]):
        for seg in [x.strip() for x in re.split(r"\s*[|｜]\s*|\s+[-–]\s+", full) if x.strip()][1:]:
            cand = _clean_title_words(_clean_person(seg))
            if cand and _norm(cand) != _norm(artist) and len(cand) > 2 and not re.match(r"^(feat|ft|official|full)", cand, re.I):
                title = cand
                break
    # "BOHEMIA - Ek Tera Pyar ...": artist leads the title
    lead = re.match(r"^([A-Z][\w ]{2,30}?)\s+[-–:]\s+(.+)$", title)
    if lead and _norm(lead.group(1)) == _norm(artist.split(",")[0]):
        title = _clean_title_words(lead.group(2)) or title
    return title[:80], artist


def collect_recent():
    """2025-2027 releases: soundtrack albums and new singles from archive.org."""
    out = []
    order = 0
    for item, lang in RECENT_ITEMS.items():
        m = load_meta(item)
        if not m:
            print(f"  skip {item}: metadata unavailable", file=sys.stderr)
            continue
        md = m.get("metadata", {})
        lic = md.get("licenseurl") or ""
        lic_short = "Public Domain Mark 1.0" if "mark/1.0" in lic else "Personal library (archive.org)"
        album = _clean_text(good_str(md.get("album")) or good_str(md.get("title")) or "")
        album = _clean_title_words(re.sub(r"\s*\d{4}\s*$", "", re.sub(r"\b(?:\d{2,4}\s*kbps|mp3|320k?)\b", " ", album, flags=re.I)))
        if album and (len(album) > 32 or album.lower() in ("unknown", "various artists") or _is_uploader(album)):
            album = ""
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
            name = f.get("name", "")
            raw_title = good_str(f.get("title"))
            raw_artist = good_str(f.get("artist"))
            if not raw_title:
                stem = clean(re.sub(r"\.mp3$", "", name.split("/")[-1], flags=re.I).replace("_", " "))
                stem = re.sub(r"^\d{1,3}\s*[-._)\s]\s*", "", stem)
                stem = _WEB_RIP_RE.sub(" ", stem)
                stem = re.sub(r"[-_ ]+\d{2,4}\s*kbps.*$", "", stem, flags=re.I)
                raw_title = clean(stem)
            if not raw_title:
                continue
            if _FOREIGN_ARTIST_RE.search(raw_title + " " + raw_artist):
                continue  # non-Indian songs inside a mixed playlist upload
            title, artist = recent_title_artist(raw_title, raw_artist)
            if not title or len(title) < 2:
                continue
            if re.search(r"\b(jukebox|non[- ]?stop|mashup|\bmix\b|ringtone|status|slowed|reverb)\b", title, re.I) and length > 420:
                continue
            al = album or good_str(f.get("album"))
            if al and (al.lower().startswith("unknown") or _is_uploader(al)):
                al = ""
            out.append({
                "_extra_tags": ["recent"] + (["party"] if lang == "punjabi" else []),
                "title": title,
                "artist": artist[:60],
                "album": al,
                "year": None,
                "license": lic_short,
                "url": file_url(item, name),
                "duration": round(length),
                "kbps": round(size * 8 / length / 1000),
                "lang": lang,
                "popularity": 0,
                "source_page": f"https://archive.org/details/{item}",
                "item": item,
                "_folder": "_recent",
                "_md5": f.get("md5", ""),
            })
            added += 1
            order += 1
        print(f"  {item}: {added} hq recent", file=sys.stderr)
    # round-robin by item so albums/singles mix in "New releases"
    by_item = {}
    for r in out:
        by_item.setdefault(r["item"], []).append(r)
    queues = list(by_item.values())
    mixed = []
    idx = 0
    while any(idx < len(q) for q in queues):
        for q in queues:
            if idx < len(q):
                mixed.append(q[idx])
        idx += 1
    seen = set()
    deduped = []
    for r in mixed:
        key = (_norm(r["title"]), r["duration"] // 4)
        if key in seen:
            continue
        seen.add(key)
        deduped.append(r)
    for i, r in enumerate(deduped):
        r["popularity"] = POP_RECENT - i
    return deduped


def collect_modern():
    """Modern 2010s-2020s hits from personal archive.org music libraries."""
    out = []
    order = 0
    for item, layout in MODERN_ITEMS.items():
        m = load_meta(item)
        if not m:
            print(f"  skip {item}: metadata unavailable", file=sys.stderr)
            continue
        md = m.get("metadata", {})
        lic = md.get("licenseurl") or ""
        lic_short = "Public Domain Mark 1.0" if "mark/1.0" in lic else "Personal library (archive.org)"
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
            name = f.get("name", "")
            parts = name.split("/")
            folder = parts[1] if len(parts) >= 3 else ""
            if isinstance(layout, dict):
                lang = layout.get(folder)
                if not lang:
                    continue
            else:
                lang = layout
            raw_title = good_str(f.get("title")) or parts[-1]
            if re.search(r"\b(jukebox|non[- ]?stop|mashup|\bmix\b)", raw_title + " " + name, re.I) and length > 420:
                continue  # long mixes, not songs
            title, artist = modern_title_artist(f, folder, lang)
            if not title:
                continue
            album = good_str(f.get("album"))
            if album and (album.lower().startswith("unknown") or _is_uploader(album)):
                album = ""
            is_modern = isinstance(layout, dict) or item in (
                "DownloadBollywoodSongs_201603", "Songs.PK03EkVillainZaroorat", "2018HindiSongs",
            )
            extra_tags = {
                "Party": ["party"], "Old-Songs": ["old"], "Love-Songs": ["romantic"],
                "Punjabi-Songs": ["punjabi", "party"], "English-Songs": ["english"],
                "Devotional": ["devotional"], "Mood-off": ["romantic"], "Arijit": ["romantic"],
                "Mashup-Songs": ["party"], "Chill": ["chill"],
            }.get(folder, [])
            out.append({
                "_extra_tags": extra_tags,
                "title": title,
                "artist": artist,
                "album": album,
                "year": None,
                "license": lic_short,
                "url": file_url(item, name),
                "duration": round(length),
                "kbps": round(size * 8 / length / 1000),
                "lang": lang,
                "popularity": 0,
                "source_page": f"https://archive.org/details/{item}",
                "item": item,
                "_folder": folder,
                "_md5": f.get("md5", ""),
            })
            added += 1
        print(f"  {item}: {added} hq modern", file=sys.stderr)
    # Interleave the modern collections round-robin so the top of the "Popular"
    # list mixes singer folders, party, 90s classics and English hits instead of
    # one long folder block.
    by_item = {}
    for r in out:
        by_item.setdefault((r["item"], r.get("_folder", "")), []).append(r)
    queues = list(by_item.values())
    mixed = []
    idx = 0
    while any(idx < len(q) for q in queues):
        for q in queues:
            if idx < len(q):
                mixed.append(q[idx])
        idx += 1
    for i, r in enumerate(mixed):
        r["popularity"] = (POP_MODERN - i) if r["item"] == "non-stop-party-jukebox-2024" or r["item"] in (
            "DownloadBollywoodSongs_201603", "Songs.PK03EkVillainZaroorat", "2018HindiSongs",
        ) else (POP_HINDI - i)
    return mixed


def collect_hindi():
    items = search_items(f'uploader:"{HINDI_UPLOADER}" AND mediatype:audio', 100)
    items = [x for x in items if x["identifier"].startswith("best-of-") and not x["identifier"].startswith("hindi-remix")]
    print(f"hindi items: {len(items)}", file=sys.stderr)
    with concurrent.futures.ThreadPoolExecutor(max_workers=6) as ex:
        metas = dict(zip([x["identifier"] for x in items], ex.map(load_meta, [x["identifier"] for x in items])))
    out = []
    for info in items:
        item = info["identifier"]
        # Tier popularity: modern decades rank above old ones; small bonus from
        # the item's own download count so newer best-of collections lead.
        ym = re.search(r"(?:19|20)(\d{2})", item)
        year_num = int(ym.group(0)) if ym else 0
        pop = POP_HINDI + max(0, year_num - 1990) * 150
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
                "popularity": POP_ENGLISH,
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
            t = re.split(r"\s*[|｜]\s*", t)[0].strip() or t
            t = re.sub(r"#\S+", " ", t)
            t = re.sub(r"\s+", " ", t).strip(" -|") or t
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
                "popularity": POP_BHOJPURI,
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
        tg = derive_tags(text, r["lang"])
        for t in r.get("_extra_tags") or []:
            if t not in tg:
                tg.append(t)
        item = {
            "id": tid,
            "title": r["title"],
            "artist": r["artist"] or "Various Artists",
            "license": r["license"],
            "url": r["url"],
            "duration": r["duration"],
            "lang": r["lang"],
            "tags": tg,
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
    ap.add_argument("--skip-modern", action="store_true")
    ap.add_argument("--skip-recent", action="store_true")
    args = ap.parse_args()
    rows = []
    if not args.skip_recent:
        rows += collect_recent()
    if not args.skip_modern:
        rows += collect_modern()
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
        "Bundled music catalogue (high-quality MP3s, >= 256 kbps). 2025-2027 Hindi/Punjabi releases "
        "(Dhurandhar / Dhurandhar The Revenge 2025-26 soundtracks, Saiyaara 2025, Hindi Hits 320, "
        "new Punjabi singles); Modern 2010s-2020s Bollywood hits "
        "from personal archive.org music libraries (non-stop-party-jukebox-2024, DownloadBollywoodSongs_201603, "
        "Songs.PK03EkVillainZaroorat, 2018HindiSongs); Hindi film hits from the archive.org 'Best of ... "
        "Bollywood Songs' series (Public Domain Mark); English popular/jazz recordings from the Popular "
        "Jazz Archive collections (public domain / CC0); Bhojpuri hits from the CC BY 4.0 collection; "
        "plus the original open-licensed Hindi/Bhojpuri/English tracks. "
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
