#!/usr/bin/env bash
#
# ptymatrix.sh -- zz <-> C lrzsz on a real pty (tests/ptytest.py), the way
# a terminal emulator sees it: ZModem and YModem, both directions, plus
# ZModem with fault injection (ZRPOS resync), and -v: whatever zz prints
# must not end up in the data stream (the pty is also its stderr).
#
# Usage:
#   ./tests/ptymatrix.sh [ZZ]
#
# ZZ defaults to target/release/zz. The C lrzsz reference comes from
# $LSZ/$LRZ, else lsz/lrz in PATH (same as interop.sh).
# A case passes only if the file arrives intact, both sides exit 0, and no
# -v progress text went onto the line; clean ZModem cases must also need
# no resync (exactly one ZRPOS, the initial one).

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
ZZ="$(realpath "${1:-$SCRIPT_DIR/../target/release/zz}")"
LSZ="${LSZ:-$(command -v lsz || echo lsz)}"
LRZ="${LRZ:-$(command -v lrz || echo lrz)}"

for bin in "$ZZ" "$LSZ" "$LRZ"; do
    if [[ ! -x "$bin" ]]; then
        echo "ERROR: binary not found or not executable: $bin" >&2
        exit 1
    fi
done
# zz answers to lsz/lrz too: make sure the reference really is C lrzsz.
for bin in "$LSZ" "$LRZ"; do
    if ! "$bin" --version 2>&1 | grep -q lrzsz; then
        echo "ERROR: $bin is not C lrzsz; set LSZ/LRZ" >&2
        exit 1
    fi
done

python3 "$SCRIPT_DIR/ymodem_protect.py" "$ZZ"
python3 "$SCRIPT_DIR/receive_exit_code.py" "$ZZ" "$ZZ"
python3 "$SCRIPT_DIR/receive_messages.py" "$ZZ" "$ZZ"

WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT

# Both implementations pick the protocol from argv[0].
mkdir "$WORK/bin"
for n in sz rz sb rb; do
    ln -s "$ZZ" "$WORK/bin/$n"
    printf '#!/bin/sh\nexec "%s" -v "$@"\n' "$WORK/bin/$n" > "$WORK/bin/$n-v"
    chmod +x "$WORK/bin/$n-v"
done
ln -s "$(realpath "$LSZ")" "$WORK/bin/lsz"
ln -s "$(realpath "$LSZ")" "$WORK/bin/lsb"
ln -s "$(realpath "$LRZ")" "$WORK/bin/lrz"
ln -s "$(realpath "$LRZ")" "$WORK/bin/lrb"
B="$WORK/bin"

head -c 2000000 /dev/urandom > "$WORK/2M.bin"     # not a multiple of 1024
head -c 20000000 /dev/urandom > "$WORK/20M.bin"
: > "$WORK/empty.bin"

pass=0
fail=0

# run LABEL CORRUPT ZRPOS MODE REMOTE TERM FILE
# ZRPOS: required receiver ZRPOS count, or - to not check it.
run() {
    local label=$1 corrupt=$2 zrpos=$3; shift 3
    local out
    out="$(CORRUPT="$corrupt" timeout 120 python3 "$SCRIPT_DIR/ptytest.py" "$@" 60 2>&1 || true)"
    local info
    info="$(grep -oE 'time=[0-9.]+s|rc term=[^ ]+ remote=[^ ]+|zrpos=[0-9]+|progress_on_line=[0-9]+|RESULT: [A-Z]+' <<<"$out" | tr '\n' ' ')"
    if grep -q 'RESULT: MATCH' <<<"$out" && grep -q 'rc term=0 remote=0' <<<"$out" &&
        grep -q 'progress_on_line=0$' <<<"$out" &&
        { [[ $zrpos == - ]] || grep -q "zrpos=$zrpos " <<<"$out"; }; then
        printf '  %-40s PASS  %s\n' "$label" "$info"
        pass=$((pass + 1))
    else
        printf '  %-40s FAIL  %s\n' "$label" "$info"
        sed 's/^/      /' <<<"$out" | tail -5
        fail=$((fail + 1))
    fi
}

echo "=== ZModem ==="
run "zz sz -> C lrz  2M"            0       1 down "$B/sz"   "$B/lrz" "$WORK/2M.bin"
run "zz sz -> C lrz  20M"           0       1 down "$B/sz"   "$B/lrz" "$WORK/20M.bin"
run "zz sz -> C lrz  empty"         0       1 down "$B/sz"   "$B/lrz" "$WORK/empty.bin"
run "C lsz -> zz rz  2M"            0       1 up   "$B/rz"   "$B/lsz" "$WORK/2M.bin"
run "C lsz -> zz rz  20M"           0       1 up   "$B/rz"   "$B/lsz" "$WORK/20M.bin"
run "C lsz -> zz rz  empty"         0       1 up   "$B/rz"   "$B/lsz" "$WORK/empty.bin"
echo "=== ZModem, fault injection ==="
run "zz sz -> C lrz  20M CORRUPT"   3000000 - down "$B/sz"   "$B/lrz" "$WORK/20M.bin"
run "C lsz -> zz rz  20M CORRUPT"   3000000 - up   "$B/rz"   "$B/lsz" "$WORK/20M.bin"
echo "=== ZModem -v (nothing may leak into the stream) ==="
run "zz sz -v -> C lrz  20M"        0       1 down "$B/sz-v" "$B/lrz" "$WORK/20M.bin"
run "C lsz -> zz rz -v  20M"        0       1 up   "$B/rz-v" "$B/lsz" "$WORK/20M.bin"
echo "=== YModem ==="
run "zz sb -> C lrb  2M"            0       - down "$B/sb"   "$B/lrb" "$WORK/2M.bin"
run "C lsb -> zz rb  2M"            0       - up   "$B/rb"   "$B/lsb" "$WORK/2M.bin"
run "zz sb -v -> C lrb  2M"         0       - down "$B/sb-v" "$B/lrb" "$WORK/2M.bin"
run "C lsb -> zz rb -v  2M"         0       - up   "$B/rb-v" "$B/lsb" "$WORK/2M.bin"
echo
echo "Results: $pass passed, $fail failed (out of $((pass + fail)))"
[[ $fail -eq 0 ]]

python3 "$SCRIPT_DIR/terminal_signals.py" "$ZZ"
