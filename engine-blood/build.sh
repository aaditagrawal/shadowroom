#!/usr/bin/env bash
# Compile the engine: engine-blood/build.sh /absolute/path/shadowroom-engine
# With `test` first, run the Blood tests instead. BLOOD names the compiler,
# BLOOD_CC the C compiler. Everything generated stays in the staging folder.
set -euo pipefail
here=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
root=$(cd -- "$here/.." && pwd)
blood=${BLOOD:-blood}
tools=$HOME/.local/share/chillifries-toolchain
if [[ -d $tools/bin ]]; then PATH=$PATH:$tools/bin; fi
export BLOOD_TOOLCHAIN=local
stage=${SHADOWROOM_ENGINE_STAGE:-${XDG_CACHE_HOME:-$HOME/.cache}/t3-tmp/shadowroom-engine-stage}
mkdir -p "$stage/sqlite/vendor" "$stage/kernels"
exec 9>"$stage/.build.lock"
flock 9

# Without a Clang in PATH, use the unpacked one. Its wrappers for desktop
# programs are no use here: they link a Rust GPU library into everything.
if [[ -z ${BLOOD_CC:-} ]] && ! command -v clang >/dev/null && [[ -x $tools/root/usr/bin/clang ]]; then
    printf '#!/bin/sh\nLD_LIBRARY_PATH="%s" exec "%s" "$@"\n' "$tools/root/usr/lib64" "$tools/root/usr/bin/clang" >"$stage/cc.new"
    chmod +x "$stage/cc.new"
    if cmp -s "$stage/cc.new" "$stage/cc"; then rm "$stage/cc.new"; else mv "$stage/cc.new" "$stage/cc"; fi
    export BLOOD_CC=$stage/cc
fi

# Copies a file only if it changed, so that incremental builds stay fast.
put() { cmp -s "$1" "$2" || cp "$1" "$2"; }
rm -f "${stage:?}"/*.blood
for file in "$here"/*.blood; do put "$file" "$stage/${file##*/}"; done
[[ ! -f $here/package.lock ]] || put "$here/package.lock" "$stage/package.lock"
put "$here/sqlite/sqlite.blood" "$stage/sqlite/sqlite.blood"
bash "$here/embed-models.sh" "$root/assets/models" "$stage/models.blood"

if [[ -n ${SHADOWROOM_SQLITE_DIR:-} ]]; then
    for file in sqlite3.c sqlite3.h; do
        put "$SHADOWROOM_SQLITE_DIR/$file" "$stage/sqlite/vendor/$file"
    done
else
    # A standalone build uses the same pinned archive as the full desktop.
    # Nothing is downloaded or unpacked into the source tree.
    cache=${BLOOD_NATIVE_HOME:-${XDG_CACHE_HOME:-$HOME/.cache}/blood-photo}
    mkdir -p "$cache"
    sqlite=$(mktemp -d "$stage/.sqlite.XXXXXXXX")
    trap 'rm -rf -- "$sqlite"' EXIT
    "$root/scripts/blood-native/sqlite" "$cache" "$sqlite"
    for file in sqlite3.c sqlite3.h; do put "$sqlite/$file" "$stage/sqlite/vendor/$file"; done
    rm -rf -- "$sqlite"
    trap - EXIT
fi

# The kernels are C exports, which Blood code cannot call. The staged copies
# drop that attribute, may use the C math functions on every thread, and otherwise stay identical to the standalone library.
for area in catalog codecs eyes files ingest pixels services; do
    mkdir -p "$stage/kernels/$area"
    for file in "$root/kernels/$area"/*.blood; do
        sed -e '/^@export(/d' -e 's/^extern service Libm/pub shareable extern service Libm/' "$file" >"$stage/kernels/$area/${file##*/}"
    done
done

# The same original Creator Micro profile is used by the CLI and the guide.
profile="$root/assets/controls/creator-micro.shortcuts.json"
test -s "$profile"
if grep -Fq '"###' "$profile"; then echo 'Invalid profile delimiter' >&2; exit 1; fi
{
    printf '%s\n' 'namespace shadowroom.engine'
    printf '%s' 'pub const CREATOR_MICRO_PROFILE: str = r###"'
    cat "$profile"
    printf '%s\n' '"###'
} >"$stage/controller_profile.blood"

cd "$stage"
case ${1:-} in test|check|lint) exec "$blood" "$1" ;; esac
output=${1:?usage: build.sh OUTPUT_ABSOLUTE_PATH | test | check | lint}
[[ $output == /* ]] || { echo "The output path must be absolute." >&2; exit 1; }
[[ -f package.lock ]] || "$blood" pkg lock
mkdir -p "$(dirname -- "$output")"
built=$stage/shadowroom-engine
"$blood" build shadowroom.engine.main "${SHADOWROOM_ENGINE_MODE:---release}" -o "$built"
# The engine needs libc and libm. Anything else came from the C compiler wrapper.
extra=$(ldd "$built" | awk '{print $1}' | grep -vE '^(linux-vdso|libc|libm|libdl|libpthread)\.so|ld-linux' || true)
if [[ -n $extra ]]; then
    printf 'BLOOD_CC links libraries the engine must not have:\n%s\n' "$extra" >&2
    exit 1
fi
# Replace the old program in one step, even while it runs.
cp "$built" "$output.new.$$"
mv -f "$output.new.$$" "$output"
