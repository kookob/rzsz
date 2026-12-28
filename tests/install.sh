#!/usr/bin/env bash
#
# install.sh must refuse to put Linux binaries on another system, before it
# asks for root or downloads anything.

set -euo pipefail

INSTALLER="$(cd "$(dirname "$0")/.." && pwd)/install.sh"
WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT

# A Mac, as far as the installer can tell, where every download fails loudly.
printf '#!/bin/sh\n[ "$1" = -m ] && echo arm64 || echo Darwin\n' > "$WORK/uname"
printf '#!/bin/sh\necho DOWNLOAD; exit 1\n' | tee "$WORK/curl" > "$WORK/wget"
chmod +x "$WORK"/*

status=0
out="$(PATH="$WORK:$PATH" bash "$INSTALLER" 2>&1 </dev/null)" || status=$?
if [[ $status -ne 1 ]] || ! grep -q 'Linux only' <<<"$out" || grep -qE 'DOWNLOAD|requires root' <<<"$out"; then
    echo "FAIL: installer on macOS: status $status" >&2
    echo "$out" >&2
    exit 1
fi
echo "installer refuses macOS: PASS"
