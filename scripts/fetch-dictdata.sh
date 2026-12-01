#!/usr/bin/env bash
# Download the pinned dictionary data used by hanabira-build-reference
# (--jmdict-zip / --kanjidic-gz) and verify sha256s. Fails loudly on mismatch.
#
# Usage: scripts/fetch-dictdata.sh <dest-dir>
set -euo pipefail

DEST="${1:?usage: $0 <dest-dir>}"
BASE="https://github.com/elanmoridin/stronghold-hanabira/releases/download/dictdata-2024-05"

declare -A SHA=(
  [JMdict_english-2024-05-12.zip]=1bea9223bf5ac8ac60dbb30586cd989771c55310807b8d722a2c6053ed4699ae
  [kanjidic2-2024-120.xml.gz]=6e08fb36ff3b47885526ba12530f79d2f277690b3278cc24ac45a33ed438d527
)

mkdir -p "$DEST"
for f in "${!SHA[@]}"; do
  out="$DEST/$f"
  if [ ! -f "$out" ] || ! echo "${SHA[$f]}  $out" | sha256sum -c --status; then
    echo "fetching $f"
    curl -fsSL --retry 3 -o "$out.tmp" "$BASE/$f"
    mv "$out.tmp" "$out"
  fi
  if ! echo "${SHA[$f]}  $out" | sha256sum -c --status; then
    echo "ERROR: sha256 mismatch for $out" >&2
    echo "  expected ${SHA[$f]}" >&2
    echo "  got      $(sha256sum "$out" | cut -d' ' -f1)" >&2
    exit 1
  fi
  echo "ok $f"
done
