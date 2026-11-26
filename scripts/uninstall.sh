#!/usr/bin/env bash
# Stop Tunel before removing its installed programs. Keep identity unless asked.
set -euo pipefail

main() {
    local purge=0
    case "$#:${1:-}" in
        0:) ;;
        1:--purge) purge=1 ;;
        *) printf 'Usage: sudo %s [--purge]\n' "$0" >&2; exit 1 ;;
    esac
    if [ "${TUNEL_TEST_ONLY_UID:-$(id -u)}" -ne 0 ]; then
        echo 'error: run this uninstaller as root with sudo.' >&2
        exit 1
    fi

    local fs_root="${TUNEL_TEST_ONLY_FS_ROOT:-}"
    local prefix="${PREFIX:-$fs_root/etc/tunel}"
    local share="${SHARE_DIR:-$fs_root/usr/local/share/tunel}"
    local operator="${OPERATOR:-}" operator_uid operator_home passwd
    if [ -z "$operator" ] && [ -d "$prefix/state-cp" ]; then
        operator=$(stat -c %U "$prefix/state-cp")
    fi
    if [ -z "$operator" ] || ! passwd=$(getent passwd "$operator"); then
        echo 'error: OPERATOR must name the existing non-root account that runs Tunel.' >&2
        echo 'Run again with sudo OPERATOR=<account> followed by this uninstaller command.' >&2
        exit 1
    fi
    IFS=: read -r operator _ operator_uid _ _ operator_home _ <<< "$passwd"
    if [ "$operator_uid" -eq 0 ]; then
        echo 'error: OPERATOR must name the existing non-root account that runs Tunel.' >&2
        echo 'Run again with sudo OPERATOR=<account> followed by this uninstaller command.' >&2
        exit 1
    fi

    local runtime="$fs_root/run/user/$operator_uid"
    local user_unit="$fs_root$operator_home/.config/systemd/user/tunel-cp.service"
    local unit units rest load_state nft_output nft_status
    local system_units=(tunneld.service tunel-updated.service tunel-wg-helper.service
        wg0-firewall.service wg-quick@wg0.service dyndns-update.timer dyndns-update.service)

    absent() { printf 'already absent: %s\n' "$1"; }
    remove_path() {
        if [ -e "$1" ] || [ -L "$1" ]; then
            rm -r -- "$1"
        else
            absent "$1"
        fi
    }
    userctl() {
        runuser -u "$operator" -- env "XDG_RUNTIME_DIR=$runtime" systemctl --user "$@"
    }
    stop_user_unit() {
        load_state=$(userctl show "$1" --property=LoadState --value)
        if [ "$load_state" = not-found ]; then
            absent "$1"
        else
            if [ "$1" = tunel-cp.service ]; then
                userctl disable "$1"
            fi
            userctl stop "$1"
        fi
    }

    if [ -d "$runtime" ]; then
        units=$(userctl list-units --all --type=service --plain --no-legend --no-pager \
            'resident-*.service' 'tunel-app-*.service')
        while read -r unit rest; do
            case "$unit" in
                resident-*.service|tunel-app-*.service) stop_user_unit "$unit" ;;
            esac
        done <<< "$units"
        stop_user_unit tunel-cp.service
    else
        absent "user manager for $operator"
    fi
    remove_path "$user_unit"
    if [ -d "$runtime" ]; then
        userctl daemon-reload
    fi

    for unit in "${system_units[@]}"; do
        load_state=$(systemctl show "$unit" --property=LoadState --value)
        if [ "$load_state" = not-found ]; then
            absent "$unit"
        else
            systemctl disable "$unit"
            systemctl stop "$unit"
        fi
    done
    if nft_output=$(LC_ALL=C nft list table inet tunel 2>&1); then
        nft delete table inet tunel
    else
        nft_status=$?
        if [[ $nft_output == *'No such file or directory'* ]]; then
            absent 'nftables table inet tunel'
        else
            printf '%s\n' "$nft_output" >&2
            exit "$nft_status"
        fi
    fi
    for unit in "${system_units[@]}"; do
        remove_path "$fs_root/etc/systemd/system/$unit"
    done
    systemctl daemon-reload
    for unit in tunneld tunel-cp tunel-resident tunel-updated tunel-wg-helper tunel-sandbox; do
        remove_path "$fs_root/usr/local/bin/$unit"
    done
    local profile="$fs_root/etc/apparmor.d/tunel-sandbox"
    local profiles="$fs_root/sys/kernel/security/apparmor/profiles"
    local loaded_profiles=''
    if [ -f "$profiles" ]; then
        loaded_profiles=$(cat "$profiles")
    fi
    if grep -Eq '^tunel-sandbox( |$)' <<< "$loaded_profiles"; then
        apparmor_parser -R "$profile"
    else
        absent 'AppArmor profile tunel-sandbox'
    fi
    remove_path "$profile"
    # Stop residents, apps and the control plane before allowing tmpfiles to
    # clean their private temporary directories.
    remove_path "$fs_root/etc/tmpfiles.d/tunel-sandbox-${operator_uid}.conf"

    echo 'Kept the tunneld user, tunel-link group and linger settings.'
    if [ "$purge" -eq 0 ]; then
        if [ "$prefix" = "$fs_root/etc/tunel" ] && [ "$share" = "$fs_root/usr/local/share/tunel" ]; then
            printf 'Kept the server identity in %s and the installer in %s. To remove them too: sudo %s/scripts/uninstall.sh --purge\n' "$prefix" "$share" "$share"
        else
            printf 'Kept the server identity in %s and the installer in %s. To remove them too: sudo env ' "$prefix" "$share"
            printf '%q ' "PREFIX=$prefix" "SHARE_DIR=$share" "$share/scripts/uninstall.sh"
            printf '%s\n' '--purge'
        fi
    else
        remove_path "$prefix"
        remove_path "$fs_root/etc/wireguard/wg0.conf"
        remove_path "$fs_root/var/lib/tunel-updated"
        remove_path "$share"
        echo 'Uninstall complete.'
    fi
}
main "$@"
