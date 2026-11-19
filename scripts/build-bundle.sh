#!/usr/bin/env bash
# Build the closed, uncompressed phone-deploy bundle used by staging and releases.
# Usage: BIN_DIR=... PWA_DIR=... COMMIT=... SUMMARY=... SCRATCH_DIR=... \
#     scripts/build-bundle.sh OUT_TAR

set -euo pipefail

if [ "$#" -ne 1 ] || [ -z "$1" ]; then
    echo "error: OUT_TAR is required" >&2
    exit 1
fi
OUT_TAR="$1"
: "${BIN_DIR:?BIN_DIR is required}"
: "${PWA_DIR:?PWA_DIR is required}"
: "${COMMIT?COMMIT is required}"
: "${SUMMARY?SUMMARY is required}"
: "${SCRATCH_DIR:?SCRATCH_DIR is required}"

for b in tunneld tunel-cp tunel-resident; do
    if [ ! -x "$BIN_DIR/$b" ]; then
        echo "error: $BIN_DIR/$b not found or not executable" >&2
        exit 1
    fi
done
if [ ! -d "$PWA_DIR" ]; then
    echo "error: PWA_DIR ($PWA_DIR) not found" >&2
    exit 1
fi
if [ -z "$(find "$PWA_DIR" -type f -print -quit)" ]; then
    echo "error: PWA_DIR ($PWA_DIR) contains no files" >&2
    exit 1
fi
if [ ! -d "$SCRATCH_DIR" ]; then
    echo "error: SCRATCH_DIR ($SCRATCH_DIR) not found" >&2
    exit 1
fi

# Only these two exact mktemp paths belong to this script.
STAGE_DIR=""
FILELIST=""
cleanup() {
    if [ -n "$STAGE_DIR" ]; then
        find "$STAGE_DIR" -depth -delete
    fi
    if [ -n "$FILELIST" ]; then
        find "$FILELIST" -delete
    fi
}
trap cleanup EXIT
STAGE_DIR="$(mktemp -d -p "$SCRATCH_DIR")"
FILELIST="$(mktemp -p "$SCRATCH_DIR")"

mkdir -p "$STAGE_DIR/bin" "$STAGE_DIR/pwa"
cp "$BIN_DIR/tunneld" "$STAGE_DIR/bin/tunneld"
cp "$BIN_DIR/tunel-cp" "$STAGE_DIR/bin/tunel-cp"
cp "$BIN_DIR/tunel-resident" "$STAGE_DIR/bin/tunel-resident"
# `-L`: dereference symlinks rather than copy them as links. `find -type f`
# below only ever sees regular files, so a symlink inside pwa/dist (common
# for a hashed-asset build's "latest" alias) would otherwise be silently
# skipped from the bundle rather than refused or included -- `-L` turns
# that into "the real bytes it points at are included," matching what a
# browser fetching that same asset actually reads.
cp -RL "$PWA_DIR/." "$STAGE_DIR/pwa/"

# meta.json: commit and a one-line summary — never a script and never a
# config file, per bundle.rs's own closed layout. `subject` is deliberately
# NOT written as its own key: `MetaJson` (crate::bundle) parses only
# `commit`/`summary` and has no `deny_unknown_fields`, so an extra key is
# silently dropped rather than refused -- writing one anyway would look like
# it reached the phone when it never could. The commit subject is already
# folded into SUMMARY by the caller when it supplies the default.
# Built with python3's json module rather than hand-quoted printf, so a
# summary containing a quote or backslash cannot break the JSON or, worse,
# escape into a shell-interpreted context.
python3 -c '
import json, sys
commit, summary, out_path = sys.argv[1:4]
with open(out_path, "w") as f:
    json.dump({"commit": commit, "summary": summary}, f)
' "$COMMIT" "$SUMMARY" "$STAGE_DIR/meta.json"

# The explicit file list this archive is built from — every entry a plain
# regular file, none of them a directory, and none prefixed with "./"
# (find, rooted at "bin"/"pwa"/"meta.json" rather than at ".", never
# produces that prefix). Sorted so the archive's entry order is
# deterministic across runs.
( cd "$STAGE_DIR" && find bin pwa meta.json -type f | LC_ALL=C sort ) > "$FILELIST"

tar -cf "$OUT_TAR" --no-recursion -C "$STAGE_DIR" -T "$FILELIST"
