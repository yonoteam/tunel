#!/usr/bin/env bash
set -euo pipefail

repo_root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
dry_run=${DRY_RUN:-0}
prefix=${PREFIX:-}
micromamba_bin=${MICROMAMBA_BIN:-$(command -v micromamba || true)}
systemctl_bin=${SYSTEMCTL_BIN:-$(command -v systemctl || true)}
hf_bin=${HF_BIN:-}
model_lock="$repo_root/asr/model.lock.json"
requirements="$repo_root/asr/requirements.lock"
template="$repo_root/deploy/tunel-asr.service"

die() { printf 'install-asr: %s\n' "$*" >&2; exit 1; }
safe_path() {
    [[ $1 == /* && $1 != *[$'\n\r\t ']* ]] || die "$2 must be an absolute path without whitespace"
}
safe_prefix() {
    local path=$1 label=$2 cursor=/ part normalized
    safe_path "$path" "$label"
    [[ $path != *'/../'* && $path != */.. && $path != *'/./'* ]] || \
        die "$label may not contain dot components"
    IFS=/ read -r -a parts <<<"${path#/}"
    for part in "${parts[@]}"; do
        [[ -n $part ]] || continue
        cursor=${cursor%/}/$part
        [[ ! -L $cursor ]] || die "$label contains a symlinked component"
        if [[ -e $cursor && ! -d $cursor ]]; then
            die "$label contains a non-directory component"
        fi
    done
    normalized=$(realpath -m -- "$path")
    [[ $normalized == "${path%/}" ]] || die "$label is not canonical"
}
safe_destination() {
    local path=$1 label=$2
    safe_path "$path" "$label"
    [[ ! -L $path ]] || die "$label may not be a symlink"
    [[ ! -e $path || -f $path ]] || die "$label must be a regular file"
}
atomic_copy() {
    local source=$1 destination=$2 temporary
    safe_destination "$destination" destination
    temporary=$(mktemp "$(dirname "$destination")/.tunel-asr-copy.XXXXXX")
    cp -- "$source" "$temporary"
    safe_destination "$destination" destination
    mv -T -- "$temporary" "$destination"
}
replace() {
    local value=$1
    value=${value//\\/\\\\}; value=${value//&/\\&}; value=${value//|/\\|}
    printf '%s' "$value"
}
render_unit() {
    local destination=$1 temporary
    safe_destination "$destination" unit-destination
    temporary=$(mktemp "$(dirname "$destination")/.tunel-asr-unit.XXXXXX")
    sed -e "s|@PYTHON@|$(replace "$python_bin")|g" \
        -e "s|@MICROMAMBA@|$(replace "$micromamba_bin")|g" \
        -e "s|@SOCKET@|$(replace "$socket_path")|g" \
        -e "s|@MODEL@|$(replace "$model_dir")|g" \
        -e "s|@MODEL_LOCK@|$(replace "$installed_lock")|g" \
        -e "s|@CUBLAS_LIB@|$(replace "$cublas_lib")|g" \
        -e "s|@CUDNN_LIB@|$(replace "$cudnn_lib")|g" \
        -e "s|@ENV_PREFIX@|$(replace "$env_prefix")|g" \
        -e "s|@STORE_DIR@|$(replace "$store_dir")|g" \
        "$template" >"$temporary"
    safe_destination "$destination" unit-destination
    mv -T -- "$temporary" "$destination"
}

if [[ $dry_run == 1 ]]; then
    [[ -n $prefix ]] || die 'DRY_RUN=1 requires caller-supplied PREFIX'
    safe_prefix "$prefix" PREFIX
    mkdir -p -- "$prefix"
    safe_prefix "$prefix" PREFIX
    micromamba_bin=${micromamba_bin:-$prefix/bin/micromamba}
    safe_path "$micromamba_bin" MICROMAMBA_BIN
    env_prefix="$prefix/env"
    python_bin="$env_prefix/bin/python"
    cublas_lib="$env_prefix/lib/python3.14/site-packages/nvidia/cublas/lib"
    cudnn_lib="$env_prefix/lib/python3.14/site-packages/nvidia/cudnn/lib"
    data_dir="$prefix/data"
    store_dir="$data_dir/state-cp/store"
    socket_path="$store_dir/asr.sock"
    model_dir="$data_dir/models/distil-large-v3.5-ct2/9793ccc07920e0f830e1dba0343efcdf0ef8c903"
    installed_lock="$prefix/model.lock.json"
    [[ ! -L $prefix/unit ]] || die 'dry-run unit directory may not be a symlink'
    mkdir -p -- "$prefix/unit"
    safe_prefix "$prefix/unit" unit-directory
    atomic_copy "$model_lock" "$installed_lock"
    atomic_copy "$requirements" "$prefix/requirements.lock"
    render_unit "$prefix/unit/tunel-asr.service"
    printf 'DRY RUN: rendered %s; no environment, model, configuration, or service was changed\n' \
        "$prefix/unit/tunel-asr.service"
    exit 0
fi

[[ -n $micromamba_bin ]] || die 'micromamba is required'
micromamba_bin=$(realpath -- "$micromamba_bin")
safe_path "$micromamba_bin" MICROMAMBA_BIN
[[ -x $micromamba_bin ]] || die 'micromamba is not executable'
[[ -n $systemctl_bin ]] || die 'systemctl is required'
systemctl_bin=$(realpath -- "$systemctl_bin")
safe_path "$systemctl_bin" SYSTEMCTL_BIN
[[ -x $systemctl_bin ]] || die 'systemctl is not executable'

# Environment creation and downloads are deliberately desk-only operations.
if ! "$micromamba_bin" env list | awk '$1 == "tunel" { found=1 } END { exit !found }'; then
    "$micromamba_bin" create -y -n tunel python=3.14.6 pip=26.1.2
fi
env_prefix=$("$micromamba_bin" run -n tunel python -c 'import sys; print(sys.prefix)')
python_bin="$env_prefix/bin/python"
[[ $($python_bin -c 'import platform; print(platform.python_version())') == 3.14.6 ]] || die 'Python lock mismatch'
"$micromamba_bin" run -n tunel python -m pip install --requirement "$requirements"
"$micromamba_bin" run -n tunel python -m pip install --no-deps "$repo_root/asr"
"$python_bin" -c 'import importlib.metadata as m, pathlib, sys
for raw in pathlib.Path(sys.argv[1]).read_text().splitlines():
    line=raw.strip()
    if not line or line.startswith("#"): continue
    name, expected=line.split("==",1)
    if m.version(name) != expected: raise SystemExit("package lock mismatch")' "$requirements"
cublas_lib="$env_prefix/lib/python3.14/site-packages/nvidia/cublas/lib"
cudnn_lib="$env_prefix/lib/python3.14/site-packages/nvidia/cudnn/lib"
for path in "$env_prefix" "$python_bin" "$cublas_lib" "$cudnn_lib"; do
    [[ -e $path ]] || die "required environment path is missing: $path"
    safe_path "$path" environment-path
done

data_dir=${XDG_DATA_HOME:-$HOME/.local/share}/tunel/asr
model_dir="$data_dir/models/distil-large-v3.5-ct2/9793ccc07920e0f830e1dba0343efcdf0ef8c903"
installed_lock="$data_dir/model.lock.json"
safe_path "$model_dir" model_dir
safe_path "$installed_lock" model_lock
mkdir -p "$data_dir" "$(dirname "$model_dir")"
if [[ -z $hf_bin ]]; then hf_bin="$env_prefix/bin/hf"; fi
hf_bin=$(realpath -- "$hf_bin")
[[ -x $hf_bin ]] || die 'Hugging Face downloader is unavailable'
safe_path "$hf_bin" HF_BIN
mapfile -t model_files < <("$python_bin" -c 'import json,sys; print("\n".join(json.load(open(sys.argv[1]))["files"]))' "$model_lock")
verify_snapshot() {
    "$python_bin" -c 'import json,sys; from pathlib import Path; from tunel_asr.distil_whisper import verify_model; verify_model(Path(sys.argv[1]), json.load(open(sys.argv[2])))' \
        "$1" "$model_lock"
}
if [[ -d $model_dir ]] && verify_snapshot "$model_dir"; then
    printf 'Keeping existing verified model at %s\n' "$model_dir"
else
    stage=$(mktemp -d "$data_dir/.model-stage.XXXXXX")
    cleanup_stage() {
        if [[ -n ${stage:-} && $stage == "$data_dir"/.model-stage.* && -d $stage ]]; then
            rm -rf -- "$stage"
        fi
    }
    trap cleanup_stage EXIT
    download_dir="$stage/download"
    assembled="$stage/verified"
    mkdir -p "$download_dir" "$assembled"
    download_args=()
    for file in "${model_files[@]}"; do
        [[ $file != */* && $file != .* ]] || die 'model lock contains an unsafe file name'
        download_args+=(--include "$file")
    done
    "$hf_bin" download distil-whisper/distil-large-v3.5-ct2 \
        --revision 9793ccc07920e0f830e1dba0343efcdf0ef8c903 \
        --local-dir "$download_dir" \
        "${download_args[@]}"
    for file in "${model_files[@]}"; do
        source_file="$download_dir/$file"
        [[ -f $source_file && ! -L $source_file ]] || \
            die 'downloaded model file is missing or not regular'
        install -m 0444 -- "$source_file" "$assembled/$file"
    done
    verify_snapshot "$assembled"
    if [[ -e $model_dir ]]; then
        quarantine="$model_dir.invalid.$(date +%s).$$"
        mv -- "$model_dir" "$quarantine"
        if ! mv -- "$assembled" "$model_dir"; then
            mv -- "$quarantine" "$model_dir"
            die 'could not activate verified model'
        fi
        printf 'Preserved invalid previous model at %s\n' "$quarantine"
    else
        mv -- "$assembled" "$model_dir"
    fi
    cleanup_stage
    trap - EXIT
fi
atomic_copy "$model_lock" "$installed_lock"

cp_config=${TUNEL_CP_CONFIG:-/etc/tunel/cp.toml}
[[ -f $cp_config ]] || die "control-plane config is missing: $cp_config"
store_dir=$("$python_bin" -c 'import sys,tomllib; print(tomllib.load(open(sys.argv[1],"rb"))["store_dir"])' "$cp_config")
safe_path "$store_dir" store_dir
[[ -d $store_dir ]] || die 'control-plane store directory does not exist'
socket_path="$store_dir/asr.sock"

unit_dir=${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user
unit_path="$unit_dir/tunel-asr.service"
safe_path "$unit_path" unit_path
mkdir -p "$unit_dir"
render_unit "$unit_path"
"$systemctl_bin" --user daemon-reload
if "$systemctl_bin" --user is-enabled --quiet tunel-asr.service; then
    "$systemctl_bin" --user restart tunel-asr.service
else
    "$systemctl_bin" --user enable --now tunel-asr.service
fi
printf 'Installed verified local dictation service and model; unit: %s\n' "$unit_path"
