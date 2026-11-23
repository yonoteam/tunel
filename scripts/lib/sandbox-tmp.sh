# Sourced by the desk installer. Callers pin DEST; fixtures use scratch paths.
# Temporary siblings have no .conf suffix, so tmpfiles never reads half a rule.
sandbox_tmp_rule_destination() {
    [ ! -L "$1" ] && { [ ! -e "$1" ] || [ -f "$1" ]; }
}

sandbox_tmp_rule_backup() {
    local dest="$1" backup="$2"
    sandbox_tmp_rule_destination "$dest" || return 1
    if [ -e "$dest" ]; then
        cp -- "$dest" "$backup" || return 1
    fi
}

sandbox_tmp_rule_publish() {
    local dest="$1" operator_uid="$2" staged
    case "$operator_uid" in ''|*[!0-9]*) return 1 ;; esac
    sandbox_tmp_rule_destination "$dest" || return 1
    staged=$(mktemp "${dest}.XXXXXXXX") || return 1
    printf 'x /tmp/tunel-sandbox-%s-* - - - -\n' "$operator_uid" > "$staged" || return 1
    chmod 0644 "$staged" || return 1
    mv -f -- "$staged" "$dest" || return 1
}

sandbox_tmp_rule_restore() {
    local dest="$1" backup="$2" had_previous="$3" staged
    sandbox_tmp_rule_destination "$dest" || return 1
    case "$had_previous" in
        1)
            [ -f "$backup" ] && [ ! -L "$backup" ] || return 1
            staged=$(mktemp "${dest}.XXXXXXXX") || return 1
            cp -- "$backup" "$staged" || return 1
            chmod 0644 "$staged" || return 1
            mv -f -- "$staged" "$dest" || return 1
            ;;
        0) if [ -e "$dest" ]; then unlink -- "$dest" || return 1; fi ;;
        *) return 1 ;;
    esac
}
