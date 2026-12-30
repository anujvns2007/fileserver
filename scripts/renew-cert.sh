#!/bin/sh
# Renew the *.my.local-ip.co wildcard certificate from local-ip.co and install it
# into certs/. No restart needed: a running server started with --cert-dir watches
# these files and hot-reloads the TLS config within ~10 seconds.
#
# Run from cron (monthly is plenty), e.g.:
#   0 4 1 * * /path/to/fileserver/scripts/renew-cert.sh /path/to/fileserver/certs >> /tmp/fileserver-cert.log 2>&1
set -eu
DIR="${1:-$(dirname "$0")/../certs}"
mkdir -p "$DIR"
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
echo "Downloading certificate from local-ip.co ..."
curl -fsSL -o "$TMP/server.pem" "http://local-ip.co/cert/server.pem"
curl -fsSL -o "$TMP/server.key" "http://local-ip.co/cert/server.key"
curl -fsSL -o "$TMP/chain.pem"  "http://local-ip.co/cert/chain.pem"
# Sanity-check the download before replacing anything.
openssl x509 -in "$TMP/server.pem" -noout -subject >/dev/null 2>&1 || { echo "bad cert downloaded" >&2; exit 1; }
openssl pkey -in "$TMP/server.key" >/dev/null 2>&1 || { echo "bad key downloaded" >&2; exit 1; }
if cmp -s "$TMP/server.pem" "$DIR/server.pem" 2>/dev/null; then
  echo "Certificate is already current; nothing to do."
  exit 0
fi
cp "$TMP/server.pem" "$DIR/server.pem.new"
cp "$TMP/server.key" "$DIR/server.key.new"
cp "$TMP/chain.pem"  "$DIR/chain.pem.new"
mv "$DIR/server.pem.new" "$DIR/server.pem"
mv "$DIR/server.key.new" "$DIR/server.key"
mv "$DIR/chain.pem.new"  "$DIR/chain.pem"
echo "Certificate renewed:"
openssl x509 -in "$DIR/server.pem" -noout -subject -dates
echo "Done. A running server with --cert-dir hot-reloads the new cert within ~10s (no restart needed)."
