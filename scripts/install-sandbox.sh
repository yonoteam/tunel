#!/usr/bin/env bash
# install-sandbox.sh — install tunel-sandbox and its AppArmor profile.
#
# Not run on its own: install.sh and scripts/update-deploy.sh call it, each
# before it restarts any daemon, and a non-zero exit here must end that script.
# Residents and apps are started through this binary, so a server without a
# working copy refuses every launch, and a restart onto code that expects a
# newer sandbox than the installed one would take launching away.
#
# Inputs (environment):
#   SRC        the built tunel-sandbox (required unless DRY_RUN)
#   CP_BIN     the candidate tunel-cp, for the closing protection check
#   OPERATOR   the account the control plane runs as; its primary group owns
#              the installed binary, so only that account can run it
#   PREFIX     where DRY_RUN renders the profile (default /etc/tunel)
#   DRY_RUN    install nothing: render the profile under PREFIX, syntax-check
#              it, and print each command that would run
#
# The profile has one job: allow the binary to create a user namespace on
# hosts that restrict unprivileged ones. It is installed at the one path the
# profile names, so no development host setting is needed on a server.
set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PREFIX="${PREFIX:-/etc/tunel}"
source "$HERE/lib/sandbox-tmp.sh" || { echo "error: cannot load sandbox tmpfiles rule helper" >&2; exit 1; }
BIN=/usr/local/bin/tunel-sandbox
# A real install reads the shipped profile and writes the one AppArmor path;
# neither is overridable, so what root installs is always the constrained text.
# A dry run may point at other files and say what the kernel has.
PROFILE_SRC="$HERE/../deploy/apparmor/tunel-sandbox"
PROFILE_DST=/etc/apparmor.d/tunel-sandbox
if [ -n "${DRY_RUN:-}" ]; then
    PROFILE_SRC="${PROFILE_SRC_OVERRIDE:-$PROFILE_SRC}"
fi
# What `tunel-sandbox --interface-version` must print: the version the
# tunel-cp being installed was built against.
EXPECTED="${EXPECTED_INTERFACE:-}"

die() { echo "error: $*" >&2; exit 1; }

OPERATOR="${OPERATOR:-${SUDO_USER:-}}"
[ -n "$OPERATOR" ] || die "OPERATOR is not set and \$SUDO_USER is empty — run install.sh or scripts/update-deploy.sh with: sudo OPERATOR=<account>"
[ "$OPERATOR" != "root" ] || die "OPERATOR must not be root: it is the account that runs tunel-cp"
[ -f "$PROFILE_SRC" ] || die "no AppArmor profile at $PROFILE_SRC"
[ -n "${CP_BIN:-}" ] || die "CP_BIN must name the built candidate tunel-cp"

if [ -n "${DRY_RUN:-}" ]; then
    GROUP="$(id -gn "$OPERATOR" 2>/dev/null || echo "<primary group of $OPERATOR>")"
else
    [ "$(id -u)" -eq 0 ] || die "must run as root"
    [ -x "$CP_BIN" ] || die "candidate tunel-cp is not executable: $CP_BIN"
    [ -x "${SRC:-}" ] || die "no built tunel-sandbox at ${SRC:-<SRC unset>} — run: cargo build --release -p tunel-sandbox"
    [ -n "$EXPECTED" ] || die "EXPECTED_INTERFACE is not set (the caller reads it from the built tunel-cp: tunel-cp sandbox-interface)"
    id "$OPERATOR" >/dev/null 2>&1 || die "OPERATOR=$OPERATOR is not an account on this host"
    runuser -u "$OPERATOR" -- test -x "$CP_BIN" ||
        die "$OPERATOR cannot run candidate tunel-cp $CP_BIN. Nothing has been installed or restarted."
    GROUP="$(id -gn "$OPERATOR")"
fi

OPERATOR_UID="$(id -u "$OPERATOR" 2>/dev/null)" || {
    if [ -n "${DRY_RUN:-}" ]; then OPERATOR_UID="<uid of $OPERATOR>"; else die "cannot read operator uid"; fi
}
TMP_RULE="/etc/tmpfiles.d/tunel-sandbox-${OPERATOR_UID}.conf"

# AppArmor is judged by the running kernel, not by files that may be left
# behind. A kernel with it and no parser is a failure, not a skip.
have_apparmor=0
if [ -d /sys/kernel/security/apparmor ] || grep -qx Y /sys/module/apparmor/parameters/enabled 2>/dev/null; then
    have_apparmor=1
fi
if [ -n "${DRY_RUN:-}" ] && [ -n "${APPARMOR_KERNEL:-}" ]; then
    have_apparmor="$APPARMOR_KERNEL"
fi
if [ "$have_apparmor" -eq 1 ] && ! command -v apparmor_parser >/dev/null 2>&1; then
    die "this kernel enforces AppArmor but apparmor_parser is not installed (apt install apparmor). Nothing has been restarted."
fi

echo "== tunel-sandbox =="

# The new profile is compiled, and nothing loaded or written, before anything
# is replaced: a profile the parser refuses leaves the installed sandbox as it
# was.
precheck="apparmor_parser -QT -r $PROFILE_SRC"
if [ -n "${DRY_RUN:-}" ]; then
    mkdir -p "$PREFIX"
    cp "$PROFILE_SRC" "$PREFIX/tunel-sandbox.apparmor"
    echo "   DRY_RUN: rendered the profile to $PREFIX/tunel-sandbox.apparmor"
    if [ "$have_apparmor" -eq 1 ]; then
        echo "   DRY_RUN: running the check first: $precheck"
        apparmor_parser -QT -r "$PROFILE_SRC" >/dev/null ||
            die "apparmor_parser does not accept $PROFILE_SRC. Nothing has been installed or restarted."
        echo "   DRY_RUN: would keep the current $BIN and $PROFILE_DST aside, and put them back if the load or the interface check fails"
    else
        echo "   DRY_RUN: would keep the current $BIN aside, and put it back if the interface check fails"
    fi
    echo "   DRY_RUN: would back up $TMP_RULE before managed changes, restoring it on failure"
    echo "   DRY_RUN: would atomically publish (0644) $TMP_RULE: x /tmp/tunel-sandbox-${OPERATOR_UID}-* - - - -"
    echo "   DRY_RUN: would run: install -m 0750 -o root -g $GROUP ${SRC:-<built tunel-sandbox>} $BIN"
    if [ "$have_apparmor" -eq 1 ]; then
        echo "   DRY_RUN: would run: install -m 0644 -o root -g root $PROFILE_SRC $PROFILE_DST"
        echo "   DRY_RUN: would run: apparmor_parser -r $PROFILE_DST"
    else
        echo "   DRY_RUN: this kernel has no AppArmor; the profile would be skipped"
    fi
    echo "   DRY_RUN: would run: runuser -u $OPERATOR -- $BIN --interface-version"
    echo "   DRY_RUN: would run: runuser -u $OPERATOR -- $CP_BIN check-private-tmp"
    exit 0
fi

if [ "$have_apparmor" -eq 1 ]; then
    apparmor_parser -QT -r "$PROFILE_SRC" >/dev/null ||
        die "apparmor_parser does not accept $PROFILE_SRC. Nothing has been installed or restarted."
    echo "   $PROFILE_SRC accepted by apparmor_parser"
fi

# What is installed now is kept aside, so a load or a check that fails puts it
# back. A file kept beside the profile in /etc/apparmor.d would itself be
# loaded at boot, so both go to a directory of their own.
aside="$(mktemp -d)" || die "could not make a directory to keep the current sandbox in. Nothing has been installed or restarted."
trap 'rm -rf "$aside"' EXIT
had_bin=0
had_profile=0
had_tmp_rule=0
[ ! -e "$TMP_RULE" ] || had_tmp_rule=1
sandbox_tmp_rule_backup "$TMP_RULE" "$aside/tmp-rule" ||
    die "could not back up $TMP_RULE. Nothing has been installed or restarted."
if [ -e "$BIN" ]; then
    cp -p "$BIN" "$aside/bin" || die "could not keep $BIN aside. Nothing has been installed or restarted."
    had_bin=1
fi
if [ "$have_apparmor" -eq 1 ] && [ -e "$PROFILE_DST" ]; then
    cp -p "$PROFILE_DST" "$aside/profile" || die "could not keep $PROFILE_DST aside. Nothing has been installed or restarted."
    had_profile=1
fi
loaded=0

# Puts back what was kept aside, or, on a first install, takes away what this
# run placed, then ends the script with `$1` and what the restore did.
restore_and_die() {
    local cause="$1" note=""
    sandbox_tmp_rule_restore "$TMP_RULE" "$aside/tmp-rule" "$had_tmp_rule" ||
        note="$note The previous $TMP_RULE could not be restored."
    if [ "$had_bin" -eq 1 ]; then
        # A new inode, never a write into the running file: a sandbox
        # between its start and its exec holds it open.
        install -m 0750 -o root -g "$GROUP" "$aside/bin" "$BIN" ||
            note="$note The previous $BIN could not be put back."
    else
        rm -f "$BIN" || note="$note $BIN could not be removed."
    fi
    if [ "$have_apparmor" -eq 1 ]; then
        if [ "$had_profile" -eq 1 ]; then
            if ! cp -p "$aside/profile" "$PROFILE_DST"; then
                note="$note The previous $PROFILE_DST could not be put back."
            elif ! apparmor_parser -r "$PROFILE_DST"; then
                note="$note The previous profile was put back but apparmor_parser could not load it again."
            fi
        else
            if [ "$loaded" -eq 1 ] && ! apparmor_parser -R "$PROFILE_DST"; then
                note="$note The profile this run loaded could not be unloaded."
            fi
            rm -f "$PROFILE_DST" || note="$note $PROFILE_DST could not be removed."
        fi
    fi
    if [ -z "$note" ]; then
        if [ "$had_bin" -eq 1 ]; then
            note=" The previous sandbox was put back."
        else
            note=" What this run installed was removed."
        fi
    fi
    die "$cause.$note Nothing has been restarted."
}

sandbox_tmp_rule_publish "$TMP_RULE" "$OPERATOR_UID" ||
    restore_and_die "could not publish $TMP_RULE"

# Binary first, then profile: the profile is attached by path at the moment
# the binary is next executed, so either order works, and both are put back
# together if anything after this fails.
install -m 0750 -o root -g "$GROUP" "$SRC" "$BIN" ||
    restore_and_die "could not install $BIN"
echo "   $BIN (0750 root:$GROUP)"

if [ "$have_apparmor" -eq 1 ]; then
    install -m 0644 -o root -g root "$PROFILE_SRC" "$PROFILE_DST" ||
        restore_and_die "could not install $PROFILE_DST"
    apparmor_parser -r "$PROFILE_DST" ||
        restore_and_die "apparmor_parser could not load $PROFILE_DST, so the sandbox cannot create its namespace"
    loaded=1
    echo "   $PROFILE_DST loaded"
else
    echo "   this kernel has no AppArmor: no profile needed, none installed"
fi

# Run it the way the control plane will: as the operator, from the installed
# path, where the profile attaches.
got="$(runuser -u "$OPERATOR" -- "$BIN" --interface-version 2>&1)" ||
    restore_and_die "$OPERATOR could not run $BIN --interface-version: $got"
if [ "$got" != "$EXPECTED" ]; then
    restore_and_die "$BIN reports interface version '$got', expected '$EXPECTED'"
fi
echo "   $BIN --interface-version -> $got, run as $OPERATOR"

# The candidate uses the effective system configuration as the operator sees it.
runuser -u "$OPERATOR" -- "$CP_BIN" check-private-tmp ||
    restore_and_die "$CP_BIN check-private-tmp refused the effective tmpfiles configuration"
echo "   private temporary backing protected for $OPERATOR"
