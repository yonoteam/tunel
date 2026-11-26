#!/usr/bin/env bash
# Run the installer only after verifying the downloaded release signature and checksum.
set -euo pipefail

TUNEL_MINISIGN_PUBKEY='__TUNEL_MINISIGN_PUBKEY__'
fail() { printf '%s\n' "$1" >&2; exit 1; }
# Match the unset-key sentinel without duplicating its full text in the release script.
[[ $TUNEL_MINISIGN_PUBKEY != __TUNEL_* ]] || fail 'This copy of get-tunel.sh has no release key. Download it from a release.'
[[ ${TUNEL_TEST_ONLY_UID:-$(id -u)} != 0 ]] || fail 'Run get-tunel.sh as your own account, without sudo.'

OS_RELEASE=${TUNEL_TEST_ONLY_OS_RELEASE:-/etc/os-release}
ID= VERSION_ID=
[[ -r $OS_RELEASE ]] || fail 'Use Ubuntu 24.04 to install Tunel.'
source "$OS_RELEASE"
[[ $ID == ubuntu && $VERSION_ID == 24.04 ]] || fail 'Use Ubuntu 24.04 to install Tunel.'
[[ ${TUNEL_TEST_ONLY_ARCH:-$(uname -m)} == x86_64 ]] || fail 'Use an x86_64 computer to install Tunel.'
[[ -d ${TUNEL_TEST_ONLY_SYSTEMD_DIR:-/run/systemd/system} ]] || fail 'Boot this computer with systemd before installing Tunel.'
[[ $(cat "${TUNEL_TEST_ONLY_APPARMOR_ENABLED:-/sys/module/apparmor/parameters/enabled}" 2>/dev/null) == Y ]] || fail 'Enable AppArmor and restart this computer before installing Tunel.'

YES=0
case $# in
    0) ;;
    1) [[ $1 == --yes ]] || fail 'Usage: get-tunel.sh [--yes]'; YES=1 ;;
    *) fail 'Usage: get-tunel.sh [--yes]' ;;
esac
PREFIX=${PREFIX:-/etc/tunel}
# Preserve a relative prefix across the change to the download directory.
[[ $PREFIX == /* ]] || PREFIX="$PWD/$PREFIX"
MODE=first-install
if [[ -f $PREFIX/vapid_pub.txt && -f $PREFIX/tunneld.toml && -f $PREFIX/cp.toml && -d $PREFIX/state-cp && -z ${REPROVISION:-} ]]; then
    MODE=update
fi
TTY=${TUNEL_TEST_ONLY_TTY:-/dev/tty}
HAVE_TTY=0
# The piped script occupies stdin, so read operator answers through a separate terminal fd.
if { exec 3<>"$TTY"; } 2>/dev/null; then
    HAVE_TTY=1
fi
if [[ $MODE == first-install ]]; then
    WG_ENDPOINT=${TUNEL_WG_ENDPOINT:-}
    BROWSE_ROOT=${TUNEL_BROWSE_ROOT:-}
    DYNDNS=${TUNEL_DYNDNS:-0}
    if [[ $YES == 0 ]]; then
        [[ $HAVE_TTY == 1 ]] || fail 'No terminal is available. Run get-tunel.sh --yes with TUNEL_WG_ENDPOINT set.'
        if [[ -z $WG_ENDPOINT ]]; then
            public_ip=$(curl -fsS --max-time 5 https://api.ipify.org 2>/dev/null || true)
            [[ -z $public_ip ]] || WG_ENDPOINT=$public_ip:51820
        fi
        printf 'Public host and UDP port [%s]: ' "$WG_ENDPOINT" >&3
        IFS= read -r answer <&3 || fail 'No endpoint answer was read. Run get-tunel.sh --yes with TUNEL_WG_ENDPOINT set.'
        WG_ENDPOINT=${answer:-$WG_ENDPOINT}
        printf 'Browse root [%s] (empty keeps launching from the phone off): ' "$BROWSE_ROOT" >&3
        IFS= read -r answer <&3 || fail 'No browse root answer was read. Run get-tunel.sh --yes with TUNEL_BROWSE_ROOT set.'
        BROWSE_ROOT=${answer:-$BROWSE_ROOT}
        choice='y/N'
        [[ $DYNDNS != 1 ]] || choice='Y/n'
        printf 'Set up a dynamic DNS updater? [%s] ' "$choice" >&3
        IFS= read -r answer <&3 || fail 'No dynamic DNS answer was read. Run get-tunel.sh --yes with TUNEL_DYNDNS set.'
        case $answer in
            y|Y|yes|YES) DYNDNS=1 ;;
            n|N|no|NO) DYNDNS=0 ;;
            '') ;;
            *) fail 'Set TUNEL_DYNDNS to 0 or 1 and run this again.' ;;
        esac
    fi
    [[ -n $WG_ENDPOINT ]] || fail 'Set TUNEL_WG_ENDPOINT to your public host and UDP port, then run get-tunel.sh --yes.'
    [[ $DYNDNS == 0 || $DYNDNS == 1 ]] || fail 'Set TUNEL_DYNDNS to 0 or 1 and run this again.'
    CLAUDE_BIN=$(command -v claude || true)
    CODEX_BIN=$(command -v codex || true)
    [[ -n $CLAUDE_BIN || -n $CODEX_BIN ]] || fail 'Install Claude Code or Codex so claude or codex is on your PATH, then run this again.'
    # The command `command -v` can return a relative PATH entry. Pass absolute paths to sudo.
    for name in CLAUDE_BIN CODEX_BIN; do
        value=${!name}
        [[ -z $value || $value == /* ]] || printf -v "$name" '%s/%s' "$PWD" "$value"
    done
fi

SUDO=${TUNEL_TEST_ONLY_SUDO:-sudo}
APT=${TUNEL_TEST_ONLY_APT:-apt-get}
"$SUDO" "$APT" update
"$SUDO" "$APT" install -y wireguard-tools nftables minisign curl python3 socat apparmor bubblewrap

DOWNLOAD=$(mktemp -d)
# Retain verified files for inspection or an installation retry.
trap 'printf "Download directory: %s\n" "$DOWNLOAD"' EXIT
BASE_URL=${TUNEL_RELEASE_URL:-}
if [[ -z $BASE_URL ]]; then
    BASE_URL=https://github.com/yonoteam/tunel/releases/latest/download
    [[ -z ${TUNEL_VERSION:-} ]] || BASE_URL=https://github.com/yonoteam/tunel/releases/download/$TUNEL_VERSION
fi
cd "$DOWNLOAD"
curl -fsSL "${BASE_URL%/}/SHA256SUMS" -o SHA256SUMS
curl -fsSL "${BASE_URL%/}/SHA256SUMS.minisig" -o SHA256SUMS.minisig
minisign -V -P "$TUNEL_MINISIGN_PUBKEY" -m SHA256SUMS || fail 'Release signature verification failed. Download the release again.'
mapfile -t tarballs < <(sed -n 's/^[a-fA-F0-9]\{64\}  \(tunel-v[A-Za-z0-9.+-]*-x86_64-linux\.tar\.gz\)$/\1/p' SHA256SUMS)
[[ ${#tarballs[@]} == 1 ]] || fail 'The signed release must name one x86_64 Linux tarball.'
TARBALL=${tarballs[0]}
curl -fsSL "${BASE_URL%/}/$TARBALL" -o "$TARBALL"
sha256sum -c --ignore-missing SHA256SUMS || fail 'Release checksum verification failed. Download the release again.'
tar -xzf "$TARBALL"
VERSION=${TARBALL#tunel-v}
TREE=$DOWNLOAD/tunel-${VERSION%-x86_64-linux.tar.gz}
inputs=("OPERATOR=$(id -un)" "PREFIX=$PREFIX")
if [[ $MODE == first-install ]]; then
    inputs+=("WG_ENDPOINT=$WG_ENDPOINT" "WG_ADDR=${TUNEL_WG_ADDR:-10.7.0.1}")
    for name in BROWSE_ROOT DYNDNS CLAUDE_BIN CODEX_BIN; do
        [[ -z ${!name} ]] || inputs+=("$name=${!name}")
    done
fi
status=0
"$SUDO" env "${inputs[@]}" "$TREE/install.sh" || status=$?
[[ $status == 0 || $status == 10 ]] || exit "$status"
NEEDS_ADD_DEVICE=0
if [[ $MODE == first-install && ${TUNEL_SKIP_ADD_DEVICE:-0} != 1 ]]; then
    if [[ $HAVE_TTY == 1 ]]; then
        "$SUDO" /usr/local/bin/tunneld add-device --config "$PREFIX/tunneld.toml" <&3
    else
        NEEDS_ADD_DEVICE=1
    fi
fi
printf '\n== Tunel setup complete ==\n'
[[ $status != 10 ]] || printf '%s\n' 'Restart this computer before launching a resident from your phone.'
if [[ $MODE == first-install ]]; then
    printf 'Forward UDP port %s on your router to this computer.\n' "${WG_ENDPOINT##*:}"
    printf '%s\n' 'You need a public address without CGNAT.' 'Trust the Tunel CA on each phone and enrol a deploy key with the guided device setup.'
    [[ -n $BROWSE_ROOT ]] || printf '%s\n' 'Launching from the phone stays off until you set browse_root in cp.toml.'
    [[ $NEEDS_ADD_DEVICE == 0 ]] || printf 'Add a phone from a terminal: sudo /usr/local/bin/tunneld add-device --config %q\n' "$PREFIX/tunneld.toml"
else
    printf 'The configs were kept as they are. Change settings in %s/cp.toml and %s/tunneld.toml.\n' "$PREFIX" "$PREFIX"
fi
