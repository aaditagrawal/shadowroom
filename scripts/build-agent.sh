#!/usr/bin/env bash
# Optional read-only SQLite catalog inspector. The application uses its own engine.
set -euo pipefail
umask 077
root=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)
mode=${1:-build}
case $mode in test|build) ;; *) echo "Usage: $0 [test|build]" >&2; exit 2 ;; esac
# shellcheck source=blood-native/compiler
source "$root/scripts/blood-native/compiler"
output=${SHADOWROOM_AGENT_DIR:-"$root/.local/agent"}
mkdir -p "$output" "$cache"
output=$(realpath "$output")
cache=$(realpath "$cache")
compiler=$BLOOD
export BLOOD_TOOLCHAIN=local BLOOD_TOOLCHAIN_AUTO=0 BLOOD_OFFLINE=1
stage=$(mktemp -d "$cache/agent.XXXXXXXX")
publish=$(mktemp -d "$output/.new.XXXXXXXX")
trap 'rm -rf -- "$stage" "$publish"' EXIT
# Blood rejects a cache nested in the package. Keep the working copy,
# compiler cache and optional container home in separate stage directories.
src=$stage/source
export XDG_CACHE_HOME="$stage/cache"
mkdir -p "$src/sqlite" "$XDG_CACHE_HOME"
cp "$root"/agent/*.blood "$src/"
cp "$root"/agent/sqlite/*_tests.blood "$root"/engine-blood/sqlite/sqlite.blood "$src/sqlite/"
"$root/scripts/blood-native/sqlite" "$cache" "$src/sqlite/vendor"
cd "$src"
toolchain=${TOOLCHAIN:-$HOME/.local/share/chillifries-toolchain}/root/usr
if [[ -z ${BLOOD_CC:-} ]] && ! command -v clang >/dev/null && [[ -x $toolchain/bin/clang ]]; then
    printf '#!/usr/bin/env bash\nexport LD_LIBRARY_PATH=%q\nexec %q "$@"\n' \
        "$toolchain/lib64" "$toolchain/bin/clang" >"$stage/cc"
    chmod 0700 "$stage/cc"
    export BLOOD_CC="$stage/cc"
fi
if [[ -n ${BLOOD_CC:-} ]] || command -v clang >/dev/null; then
    run=("$compiler")
    binary=$publish/shadowroom-agent
else
    image=${SHADOWROOM_KERNELS_IMAGE:-localhost/shadowroom-blood:f45}
    mkdir -p "$stage/home"
    run=(podman run --rm --network none -e BLOOD_TOOLCHAIN -e BLOOD_OFFLINE -e BLOOD_TOOLCHAIN_AUTO
        -e HOME=/src/agent/home -e XDG_CACHE_HOME=/src/agent/cache -v "$(dirname "$compiler"):/opt/blood:ro,z"
        -v "$stage:/src/agent:Z" -v "$publish:/out:Z" -w /src/agent/source "$image" /opt/blood/blood)
    binary=/out/shadowroom-agent
fi
if [[ $mode == test ]]; then "${run[@]}" test; exit; fi
"${run[@]}" check
"${run[@]}" build shadowroom.agent.main -o "$binary"
test -x "$publish/shadowroom-agent"
mv -fT "$publish/shadowroom-agent" "$output/shadowroom-agent"
printf 'Built %s\n' "$output/shadowroom-agent"
