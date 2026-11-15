#!/usr/bin/env bash
set -euo pipefail

repo_root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
test_root=$(mktemp -d "${TMPDIR:-/tmp}/tunel-asr-installer.XXXXXX")
trap 'rm -rf "$test_root"' EXIT
fake_bin="$test_root/fake-bin"
call_log="$test_root/calls"
output="$test_root/output"
mkdir -p "$fake_bin"
: >"$call_log"

for command in micromamba systemctl hf; do
    command_name=$command
    printf '#!/usr/bin/env bash\nprintf "%%s|%%s\\n" %q "$*" >>%q\nexit 91\n' \
        "$command_name" "$call_log" >"$fake_bin/$command"
    chmod +x "$fake_bin/$command"
done

if DRY_RUN=1 MICROMAMBA_BIN="$fake_bin/micromamba" SYSTEMCTL_BIN="$fake_bin/systemctl" \
    HF_BIN="$fake_bin/hf" bash "$repo_root/scripts/install-asr.sh" >/dev/null 2>&1; then
    printf 'dry-run without PREFIX unexpectedly succeeded\n' >&2
    exit 1
fi

DRY_RUN=1 PREFIX="$output" MICROMAMBA_BIN="$fake_bin/micromamba" \
    SYSTEMCTL_BIN="$fake_bin/systemctl" HF_BIN="$fake_bin/hf" \
    bash "$repo_root/scripts/install-asr.sh"

[[ ! -s $call_log ]]
[[ -f $output/unit/tunel-asr.service ]]
[[ -f $output/model.lock.json ]]
[[ -f $output/requirements.lock ]]
unit=$(cat "$output/unit/tunel-asr.service")
[[ $unit == *"ExecStart=$fake_bin/micromamba run -p $output/env $output/env/bin/python -m tunel_asr.service"* ]]
[[ $unit == *"--socket $output/data/state-cp/store/asr.sock"* ]]
[[ $unit == *"Environment=LD_LIBRARY_PATH=$output/env/"* ]]
[[ $unit == *"RestrictAddressFamilies=AF_UNIX"* ]]
[[ $unit == *"UMask=0077"* ]]
[[ $unit == *"ReadWritePaths=$output/data/state-cp/store"* ]]
[[ $unit == *"Environment=XDG_CACHE_HOME=$output/data/state-cp/store/.asr-mamba-cache"* ]]
if grep -Eq '@[A-Z_]+@' "$output/unit/tunel-asr.service"; then
    printf 'rendered unit retains a placeholder\n' >&2
    exit 1
fi

outside=$(find "$test_root" -mindepth 1 -maxdepth 1 -printf '%f\n' | sort)
[[ $outside == $'calls\nfake-bin\noutput' ]]

# No dry-run write may traverse a symlinked prefix component, unit directory,
# or destination file.
outside_dir="$test_root/outside"
mkdir -p "$outside_dir"
printf 'sentinel\n' >"$outside_dir/sentinel"
ln -s "$outside_dir" "$test_root/prefix-link"
if DRY_RUN=1 PREFIX="$test_root/prefix-link/escape" \
    MICROMAMBA_BIN="$fake_bin/micromamba" SYSTEMCTL_BIN="$fake_bin/systemctl" \
    HF_BIN="$fake_bin/hf" bash "$repo_root/scripts/install-asr.sh" >/dev/null 2>&1; then
    printf 'dry-run accepted a symlinked prefix component\n' >&2; exit 1
fi
safe_unit="$test_root/safe-unit"
mkdir -p "$safe_unit"; ln -s "$outside_dir" "$safe_unit/unit"
if DRY_RUN=1 PREFIX="$safe_unit" MICROMAMBA_BIN="$fake_bin/micromamba" \
    SYSTEMCTL_BIN="$fake_bin/systemctl" HF_BIN="$fake_bin/hf" \
    bash "$repo_root/scripts/install-asr.sh" >/dev/null 2>&1; then
    printf 'dry-run accepted a symlinked unit directory\n' >&2; exit 1
fi
safe_file="$test_root/safe-file"
mkdir -p "$safe_file"; ln -s "$outside_dir/sentinel" "$safe_file/model.lock.json"
if DRY_RUN=1 PREFIX="$safe_file" MICROMAMBA_BIN="$fake_bin/micromamba" \
    SYSTEMCTL_BIN="$fake_bin/systemctl" HF_BIN="$fake_bin/hf" \
    bash "$repo_root/scripts/install-asr.sh" >/dev/null 2>&1; then
    printf 'dry-run accepted a symlinked destination\n' >&2; exit 1
fi
[[ $(cat "$outside_dir/sentinel") == sentinel ]]
[[ ! -e $outside_dir/escape && ! -e $outside_dir/tunel-asr.service ]]
[[ ! -s $call_log ]]

# Complete fake non-dry-run. The fake downloader deliberately creates the
# Hugging Face `.cache` bookkeeping that must not reach the activated model.
fake_env="$test_root/fake-env"
fake_store="$test_root/store"
fake_data="$test_root/data"
fake_config="$test_root/config"
cp_config="$test_root/cp.toml"
mkdir -p "$fake_env/bin" "$fake_store" "$fake_config" \
    "$fake_env/lib/python3.14/site-packages/nvidia/cublas/lib" \
    "$fake_env/lib/python3.14/site-packages/nvidia/cudnn/lib"
printf 'store_dir = "%s"\n' "$fake_store" >"$cp_config"
: >"$call_log"

cat >"$fake_env/bin/python" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
code=${2:-}
shift 2 || true
printf 'python|%s|%s\n' "$code" "$*" >>"$TUNEL_TEST_CALL_LOG"
case $code in
    *'print(sys.prefix)'*) printf '%s\n' "$TUNEL_TEST_ENV_PREFIX" ;;
    *'platform.python_version'*) printf '3.14.6\n' ;;
    *'importlib.metadata'*) ;;
    *'join(json.load'*) printf '%s\n' config.json model.bin preprocessor_config.json tokenizer.json vocabulary.json ;;
    *'verify_model'*)
        model=$1
        actual=$(find "$model" -mindepth 1 -maxdepth 1 -type f -printf '%f\n' | sort)
        expected=$'config.json\nmodel.bin\npreprocessor_config.json\ntokenizer.json\nvocabulary.json'
        [[ $actual == "$expected" ]]
        [[ -z $(find "$model" -mindepth 1 -maxdepth 1 ! -type f -print -quit) ]]
        ;;
    *'tomllib.load'*) printf '%s\n' "$TUNEL_TEST_STORE" ;;
    *) printf 'unexpected fake python code: %s\n' "$code" >&2; exit 92 ;;
esac
EOF
chmod +x "$fake_env/bin/python"

cat >"$fake_bin/micromamba" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
printf 'micromamba|%s\n' "$*" >>"$TUNEL_TEST_CALL_LOG"
if [[ $* == 'env list' ]]; then printf 'tunel %s\n' "$TUNEL_TEST_ENV_PREFIX"; exit 0; fi
[[ $1 == run && $2 == -n && $3 == tunel && $4 == python ]]
shift 4
if [[ ${1:-} == -m && ${2:-} == pip ]]; then exit 0; fi
exec "$TUNEL_TEST_ENV_PREFIX/bin/python" "$@"
EOF

cat >"$fake_bin/hf" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
printf 'hf|%s\n' "$*" >>"$TUNEL_TEST_CALL_LOG"
local_dir=
cache_dir=
includes=()
while (($#)); do
    case $1 in
        --local-dir) local_dir=$2; shift 2 ;;
        --cache-dir) cache_dir=$2; shift 2 ;;
        --include) includes+=("$2"); shift 2 ;;
        *) shift ;;
    esac
done
if [[ -n $local_dir && -n $cache_dir ]]; then
    printf 'fake hf: --local-dir and --cache-dir are mutually exclusive\n' >&2
    exit 93
fi
[[ -n $local_dir && -z $cache_dir && ${#includes[@]} == 5 ]]
mkdir -p "$local_dir/.cache/huggingface"
printf 'bookkeeping\n' >"$local_dir/.cache/huggingface/download.json"
for file in "${includes[@]}"; do printf 'fake-%s\n' "$file" >"$local_dir/$file"; done
EOF

cat >"$fake_bin/systemctl" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
printf 'systemctl|%s\n' "$*" >>"$TUNEL_TEST_CALL_LOG"
[[ $* != '--user is-enabled --quiet tunel-asr.service' ]]
EOF
chmod +x "$fake_bin/micromamba" "$fake_bin/hf" "$fake_bin/systemctl"

run_fake_install() {
    TUNEL_TEST_CALL_LOG="$call_log" TUNEL_TEST_ENV_PREFIX="$fake_env" \
        TUNEL_TEST_STORE="$fake_store" XDG_DATA_HOME="$fake_data" \
        XDG_CONFIG_HOME="$fake_config" TUNEL_CP_CONFIG="$cp_config" \
        MICROMAMBA_BIN="$fake_bin/micromamba" SYSTEMCTL_BIN="$fake_bin/systemctl" \
        HF_BIN="$fake_bin/hf" bash "$repo_root/scripts/install-asr.sh"
}
run_fake_install
model="$fake_data/tunel/asr/models/distil-large-v3.5-ct2/9793ccc07920e0f830e1dba0343efcdf0ef8c903"
expected=$'config.json\nmodel.bin\npreprocessor_config.json\ntokenizer.json\nvocabulary.json'
[[ $(find "$model" -mindepth 1 -maxdepth 1 -type f -printf '%f\n' | sort) == "$expected" ]]
[[ -z $(find "$model" -mindepth 1 -maxdepth 1 ! -type f -print -quit) ]]
[[ ! -e $model/.cache ]]
grep -Fq 'hf|download distil-whisper/distil-large-v3.5-ct2' "$call_log"
grep -Fq -- '--local-dir' "$call_log"
if grep -Fq -- '--cache-dir' "$call_log"; then
    printf 'installer passed mutually exclusive cache and local destinations to hf\n' >&2
    exit 1
fi
grep -Fq 'systemctl|--user daemon-reload' "$call_log"
grep -Fq 'systemctl|--user enable --now tunel-asr.service' "$call_log"
real_unit="$fake_config/systemd/user/tunel-asr.service"
grep -Fq "ExecStart=$fake_bin/micromamba run -p $fake_env $fake_env/bin/python" "$real_unit"
inode=$(stat -c %i "$model/model.bin")
hf_calls=$(grep -c '^hf|' "$call_log")
run_fake_install
[[ $(stat -c %i "$model/model.bin") == "$inode" ]]
[[ $(grep -c '^hf|' "$call_log") == "$hf_calls" ]]

printf 'ASR INSTALLER TEST PASS\n'
