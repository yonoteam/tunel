#!/usr/bin/env bash
# Package a desk install with the checkout layout and an allowlisted phone bundle.
# Usage: scripts/release-assets.sh VERSION OUTDIR
set -euo pipefail

fail() { printf 'error: %s\n' "$1" >&2; exit 1; }
[[ $# == 2 && -n $1 && -n $2 ]] || fail 'VERSION and OUTDIR are required'
VERSION=$1
OUTDIR=$2
SCRIPT_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
REPO_ROOT=${REPO_ROOT:-$(cd "$SCRIPT_DIR/.." && pwd)}
BIN_DIR=${BIN_DIR:-$REPO_ROOT/target/release}
PWA_DIR=${PWA_DIR:-$REPO_ROOT/pwa/dist}

workspace_version=$(python3 -c 'import sys, tomllib; print(tomllib.load(open(sys.argv[1], "rb"))["workspace"]["package"]["version"])' "$REPO_ROOT/Cargo.toml")
base_version=$VERSION
if [[ $VERSION =~ ^(.*)-rc\.[0-9]+$ ]]; then
    base_version=${BASH_REMATCH[1]}
fi
[[ $base_version == "$workspace_version" ]] || fail "version $VERSION does not match workspace version $workspace_version"
if [[ -e $OUTDIR ]]; then
    [[ -d $OUTDIR ]] || fail "OUTDIR ($OUTDIR) is not a directory"
    [[ -z $(find "$OUTDIR" -mindepth 1 -print -quit) ]] || fail "OUTDIR ($OUTDIR) is not empty"
fi
for binary in tunneld tunel-cp tunel-resident tunel-updated tunel-wg-helper tunel-sandbox; do
    [[ -f $BIN_DIR/$binary && -x $BIN_DIR/$binary ]] || fail "$BIN_DIR/$binary not found or not executable"
done
[[ -d $PWA_DIR && -n $(find "$PWA_DIR" -type f -print -quit) ]] || fail "PWA_DIR ($PWA_DIR) contains no files"
if ! sandbox_interface=$("$BIN_DIR/tunel-cp" sandbox-interface 2>/dev/null); then
    fail "$BIN_DIR/tunel-cp sandbox-interface failed"
fi
[[ $sandbox_interface =~ ^[0-9]+$ ]] || fail "$BIN_DIR/tunel-cp sandbox-interface did not print an integer"
PUBKEY_FILE=${PUBKEY_FILE:-$REPO_ROOT/minisign.pub}
[[ -f $PUBKEY_FILE ]] || fail "public key file $PUBKEY_FILE is missing"
if ! release_key=$(python3 - "$PUBKEY_FILE" <<'PYKEY'
import base64, sys
try:
    key = open(sys.argv[1], encoding="ascii").read().splitlines()[1]
    if len(base64.b64decode(key, validate=True)) != 42:
        raise ValueError("wrong key length")
    print(key)
except (OSError, UnicodeError, IndexError, ValueError):
    sys.exit(1)
PYKEY
); then
    fail "public key file $PUBKEY_FILE must have a base64 second line decoding to 42 bytes"
fi
# These levels describe the parts that a phone bundle cannot replace.
source "$REPO_ROOT/deploy/desk-parts.env"
COMMIT=${COMMIT-$(git -C "$REPO_ROOT" describe --always --dirty)}

# Publish assets only after assembly completes. Clean up only this run's scratch.
parent=$(dirname "$OUTDIR")
mkdir -p "$parent"
SCRATCH=$(mktemp -d "$parent/.tunel-release.XXXXXX")
cleanup() { find "$SCRATCH" -depth -delete; }
trap cleanup EXIT
ASSETS=$SCRATCH/assets
TREE=$SCRATCH/tunel-$VERSION
mkdir -p "$ASSETS" "$TREE/target/release" "$TREE/pwa/dist" "$TREE/scripts" "$SCRATCH/bundle"
for file in install.sh LICENSE README.md CONTRIBUTING.md; do
    cp "$REPO_ROOT/$file" "$TREE/$file"
done
for file in docs/development.md docs/operations.md docs/security.md docs/images/tunel-home.png; do
    mkdir -p "$TREE/$(dirname "$file")"
    cp "$REPO_ROOT/$file" "$TREE/$file"
done
printf '%s\n' "$VERSION" > "$TREE/RELEASE"
for binary in tunneld tunel-cp tunel-resident tunel-updated tunel-wg-helper tunel-sandbox; do
    cp "$BIN_DIR/$binary" "$TREE/target/release/$binary"
    chmod 0755 "$TREE/target/release/$binary"
done
cp -RL "$PWA_DIR/." "$TREE/pwa/dist/"
for script in install-sandbox.sh install-updater.sh install-wg-helper.sh update-deploy.sh preflight-cp-peer-check.sh uninstall.sh; do
    cp "$REPO_ROOT/scripts/$script" "$TREE/scripts/$script"
done
chmod 0755 "$TREE/scripts/uninstall.sh"
cp -R "$REPO_ROOT/scripts/lib" "$TREE/scripts/lib"
cp -R "$REPO_ROOT/deploy" "$TREE/deploy"
tar --owner=0 --group=0 --numeric-owner --sort=name -czf "$ASSETS/tunel-v$VERSION-x86_64-linux.tar.gz" -C "$SCRATCH" "tunel-$VERSION"
BIN_DIR="$BIN_DIR" PWA_DIR="$PWA_DIR" COMMIT="$COMMIT" SUMMARY="Tunel $VERSION" SCRATCH_DIR="$SCRATCH/bundle" \
    bash "$SCRIPT_DIR/build-bundle.sh" "$ASSETS/tunel-v$VERSION-bundle.tar"
python3 - "$ASSETS/requirements.json" "$VERSION" "$sandbox_interface" "$UPDATER" "$WG_HELPER" "$UNITS" "$CONFIG" <<'PY'
import json, sys
out, version, *levels = sys.argv[1:]
parts = dict(zip(("sandbox_interface", "updater", "wg_helper", "units", "config"), map(int, levels)))
with open(out, "w") as f:
    json.dump({"schema": 1, "version": version, "requires": parts}, f)
PY
sed "s|__TUNEL_MINISIGN_PUBKEY__|$release_key|g" "$REPO_ROOT/get-tunel.sh" > "$ASSETS/get-tunel.sh"
chmod 0755 "$ASSETS/get-tunel.sh"
(cd "$ASSETS" && sha256sum "tunel-v$VERSION-x86_64-linux.tar.gz" "tunel-v$VERSION-bundle.tar" requirements.json get-tunel.sh > SHA256SUMS)
mkdir -p "$OUTDIR"
mv "$ASSETS/"* "$OUTDIR/"
