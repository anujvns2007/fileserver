# Offline gazetteer (bundled with the app)

Used for offline reverse geocoding of photo/video coordinates (the AI search
indexer and memory reels never need the network for this).

- `cities.tsv` — cities with population ≥ 15,000 from **GeoNames**
  (`cities15000`, https://www.geonames.org/, licensed CC BY 4.0,
  https://creativecommons.org/licenses/by/4.0/). Columns:
  `name, lat, lon, country-code, population`.
- `countries.tsv` — country names (GeoNames `countryInfo`) and coarse country
  borders from **Natural Earth** (1:110m admin-0 countries, public domain,
  https://www.naturalearthdata.com/). Columns: `code, name, polygons`
  (`;`-separated polygons, `|`-separated rings, `lon,lat` pairs).

Reverse geocoding picks the nearest city within 100 km, else the containing
country polygon, else no place (open sea).
