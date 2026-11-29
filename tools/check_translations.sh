#!/bin/sh
set -eu
cd "$(dirname "$0")/.."

strict=0
if [ "${1:-}" = "--strict" ]; then
  strict=1
fi

dir=opencode-client/translations
ref=$(grep -c '<message>' "$dir/harbour-opencode.ts" || true)
bad=0

for ts in "$dir"/harbour-opencode-*.ts; do
  n=$(grep -c '<message>' "$ts" || true)
  u=$(grep -c 'type="unfinished"' "$ts" || true)
  qm=${ts%.ts}.qm

  if [ "$n" -ne "$ref" ]; then
    echo "WARN: $ts: $n messages, expected $ref"
    bad=1
  fi
  if [ "$u" -ne 0 ]; then
    echo "WARN: $ts: $u unfinished translations"
    bad=1
  fi
  if [ ! -f "$qm" ]; then
    echo "WARN: missing $qm"
    bad=1
  fi
done

if [ "$bad" -eq 0 ]; then
  echo "translations OK: $ref messages in every catalog"
fi

if [ "$strict" -eq 1 ] && [ "$bad" -ne 0 ]; then
  exit 1
fi
exit 0
