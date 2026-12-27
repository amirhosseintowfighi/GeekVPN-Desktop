#!/usr/bin/env bash
# The geo files Xray's routing reads (geosite:category-ir, geoip:ir,
# geoip:private), from the same source as the Android app's AAR.
#
# geo.lock.json pins the release and the sha256 of every file; anything else
# is refused. To move to the newest releases:
#   scripts/fetch-geo.sh --update-lock
# which also checks the files against the checksums published with them.
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
DIR="${GEO_DIR:-$ROOT/apps/desktop/src-tauri/resources/geo}"
LOCK="${GEO_LOCK:-$ROOT/scripts/geo.lock.json}"
RULES=https://github.com/Loyalsoldier/v2ray-rules-dat
GEOIP=https://github.com/Loyalsoldier/geoip
PRIVATE=geoip-only-cn-private.dat

fail() { echo "fetch-geo: $*" >&2; exit 1; }
get() { curl -fsSL --retry 3 "$1" -o "$2"; }
sha256_of() {
  if command -v sha256sum >/dev/null 2>&1; then sha256sum "$1"; else shasum -a 256 "$1"; fi | cut -d' ' -f1
}
# jq on Windows ends its lines with CRLF.
lock() { jq -r "$1 // empty" "$LOCK" | tr -d '\r'; }
newest() { git ls-remote --tags --refs "$1" | sed 's|.*refs/tags/||' | grep -E '^[0-9]{12}$' | sort | tail -1; }

mkdir -p "$DIR"
WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT

if [[ "${1:-}" == --update-lock ]]; then
  tag="$(newest "$RULES")"
  private_tag="$(newest "$GEOIP")"
  [[ -n "$tag" && -n "$private_tag" ]] || fail "could not read the newest release tags"
  base="$RULES/releases/download/$tag"
  private_url="$GEOIP/releases/download/$private_tag/$PRIVATE"
else
  [[ -f "$LOCK" ]] || fail "$LOCK is missing (scripts/fetch-geo.sh --update-lock writes one)"
  tag="$(lock .v2ray_rules_dat.tag)"
  base="$(lock .v2ray_rules_dat.url)"
  private_url="$(lock .geoip_private.url)"
  [[ -n "$base" && -n "$private_url" ]] || fail "$LOCK is malformed"
  echo "using pinned geo from $LOCK ($tag)"
fi

get "$base/geoip.dat" "$WORK/geoip.dat"
get "$base/geosite.dat" "$WORK/geosite.dat"
get "$private_url" "$WORK/$PRIVATE"

for f in geoip.dat geosite.dat "$PRIVATE"; do
  if [[ "${1:-}" == --update-lock ]]; then
    case "$f" in "$PRIVATE") sum="$private_url" ;; *) sum="$base/$f" ;; esac
    get "$sum.sha256sum" "$WORK/$f.sha256sum"
    want="$(cut -d' ' -f1 "$WORK/$f.sha256sum")"
  else
    want="$(lock ".sha256[\"$f\"]")"
    [[ -n "$want" ]] || fail "no sha256 for $f in $LOCK"
  fi
  got="$(sha256_of "$WORK/$f")"
  [[ "$got" == "$want" ]] || fail "sha256 mismatch for $f: expected $want, got $got"
  echo "sha256 ok: $f"
done

# Only checked files reach the app.
for f in geoip.dat geosite.dat "$PRIVATE"; do mv -f "$WORK/$f" "$DIR/$f"; done

if [[ "${1:-}" == --update-lock ]]; then
  jq -n --arg tag "$tag" --arg base "$base" --arg ptag "$private_tag" --arg purl "$private_url" --arg pname "$PRIVATE" \
    --arg s1 "$(sha256_of "$DIR/geoip.dat")" --arg s2 "$(sha256_of "$DIR/geosite.dat")" --arg s3 "$(sha256_of "$DIR/$PRIVATE")" \
    '{ v2ray_rules_dat: { tag: $tag, url: $base }, geoip_private: { tag: $ptag, url: $purl }, sha256: { "geoip.dat": $s1, "geosite.dat": $s2, ($pname): $s3 } }' \
    > "$WORK/lock.json"
  mv -f "$WORK/lock.json" "$LOCK"
  echo "wrote $LOCK ($tag, $private_tag)"
fi
echo "geo data in $DIR"
