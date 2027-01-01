#!/usr/bin/env bash
# Check, test or build the desktop app. Usage: build.sh OUTPUT_ABSOLUTE_PATH | --check | --test
# BLOOD is the compiler, BLOODUI_DIR a BloodUI checkout. Both are only read.
set -euo pipefail
here=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
target=${1:?usage: build.sh OUTPUT_ABSOLUTE_PATH | --check | --test}
: "${BLOOD:?set BLOOD to the Blood 0.0.23 compiler}" "${BLOODUI_DIR:?set BLOODUI_DIR to a BloodUI checkout}"
[[ $target == /* || $target == --check || $target == --test ]] || { echo "OUTPUT must be an absolute path" >&2; exit 2; }
export BLOOD_TOOLCHAIN=local

# Path dependencies must sit in one workspace, so copy both packages into a private stage.
# The stage is kept between runs: it holds the compiler's incremental store.
stage=${SHADOWROOM_BLOOD_STAGE:-${XDG_CACHE_HOME:-$HOME/.cache}/shadowroom-blood-build}
mkdir -p "$stage/desktop" "$stage/bloodui"
exec 9>"$stage/lock"
flock 9
# BloodUI's own tests and benchmarks are not needed, and batch globs only resolve at a package root.
find "$BLOODUI_DIR" -maxdepth 1 -name '*.blood' ! -name '*_tests.blood' ! -name 'benches.blood' ! -name package.blood \
    -exec cp -u -t "$stage/bloodui" {} +
sed '/^    batches: \[/,/^    \]/d' "$BLOODUI_DIR/package.blood" > "$stage/bloodui/package.blood"
find "$stage/desktop" -maxdepth 1 -type f \( -name '*.blood' -o -name '*.c' -o -name '*.h' \) -delete
find "$here" -maxdepth 1 -type f -name '*.blood' -exec cp -t "$stage/desktop" {} +
bash "$here/scripts/ax-abi.sh" > "$stage/desktop/ax_slots.blood"
printf 'Workspace { members: ["desktop", "bloodui"] }\n' > "$stage/workspace.blood"
cd "$stage"
if ! cmp -s <(cat desktop/package.blood bloodui/package.blood) manifests.seen; then
    "$BLOOD" pkg lock
    cat desktop/package.blood bloodui/package.blood > manifests.seen
fi
"$BLOOD" pkg fetch >/dev/null

# Tests load the renderer from the compiler wrapper's prefix; a built program loads it from its own folder.
renderer=$(dirname -- "$(dirname -- "${BLOOD_CC:-/usr/bin/cc}")")/lib/libwebgpu_dawn.so
[[ ! -f $renderer ]] || export LD_LIBRARY_PATH="$(dirname -- "$renderer")${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"

case $target in
--check) exec "$BLOOD" check desktop ;;
--test)
    # Test programs run from a temporary folder with a clean environment, so the path goes into them.
    [[ ! -f $renderer ]] || export CCC_OVERRIDE_OPTIONS="+-Wl,-rpath,$(dirname -- "$renderer")"
    exec "$BLOOD" test desktop ;;
esac
mkdir -p "$(dirname -- "$target")"
# SHADOWROOM_BLOOD_DEV=1 builds faster and runs slower.
"$BLOOD" build shadowroom.desktop.main ${SHADOWROOM_BLOOD_DEV:+--dev} -o "$target"
[[ ! -f $renderer ]] || cp --reflink=auto -f "$renderer" "$(dirname -- "$target")/"
# The interface font sits beside the program; main.blood points Fontconfig at it.
fonts="$(dirname -- "$target")/shadowroom-fonts"
mkdir -p "$fonts"
cp "$here/../assets/fonts/geistmono/GeistMono[wght].ttf" "$fonts/GeistMono.ttf"
cp "$here/../assets/fonts/geistmono/OFL.txt" "$fonts/OFL.txt"
