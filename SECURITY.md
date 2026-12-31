# Security

Photo Sync is designed for a trusted local network (LAN). It is not an
internet-facing service.

## Reporting a vulnerability

Please email anuj.vns2007@gmail.com with a description and reproduction steps.
Do not open a public issue for security problems.

## What is in scope

- Loopback-only admin routes (`/api/admin/*`, `/api/accounts`, `/api/server/info`,
  `/api/qr`, `/api/search/models*`, `/api/search/reindex`) must stay unreachable
  from non-loopback clients.
- Path traversal in uploads/downloads/models must be rejected.
- Password storage (Argon2id with per-user salt; legacy SHA-256 hashes are
  upgraded on next login).

## Controls in place

- Argon2id password hashing (legacy SHA-256 upgraded on login).
- Per-IP login rate limit: 10 failures → 30 s lockout (HTTP 429 + Retry-After).
- Loopback-only admin/usage/quota/model routes.
- Optional total and per-account storage quotas; disk-free guard (64 MB).

## Known design limits

- No session tokens: requests are attributed by the `X-Device` header (the LAN
  is trusted).
- Plain-HTTP mode (`--http`) sends credentials in clear text; use HTTPS.
