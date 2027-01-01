#!/usr/bin/env bash
# Compile the remote helper: remote-blood/build.sh /absolute/path/shadowroom-remote
# BLOOD names the compiler, BLOOD_CC the C compiler, SHADOWROOM_REMOTE_STAGE the
# folder for everything generated. Nothing is written to the source tree.
set -euo pipefail
umask 077
here=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
root=$(cd -- "$here/.." && pwd)
blood=${BLOOD:-blood}
output=${1:?usage: build.sh OUTPUT_ABSOLUTE_PATH}
[[ $output == /* ]] || { echo "The output path must be absolute." >&2; exit 1; }
[[ $(uname -sm) == "Linux x86_64" ]] || { echo "This helper is built for Linux x86-64 only." >&2; exit 1; }
tools=$HOME/.local/share/chillifries-toolchain
if [[ -d $tools/bin ]]; then PATH=$PATH:$tools/bin; fi
export BLOOD_TOOLCHAIN=local BLOOD_TOOLCHAIN_AUTO=0
stage=${SHADOWROOM_REMOTE_STAGE:-${XDG_CACHE_HOME:-$HOME/.cache}/t3-tmp/shadowroom-remote-stage}
[[ $stage == /* ]] || { echo "SHADOWROOM_REMOTE_STAGE must be absolute." >&2; exit 1; }
mkdir -p "$stage/kernels" "$stage/picture" "$(dirname -- "$output")"
exec 9>"$stage/.build.lock"
flock 9

# Without a Clang in PATH, use the unpacked one. Its wrappers for desktop
# programs are no use here: they link graphics libraries into everything.
if [[ -z ${BLOOD_CC:-} ]] && ! command -v clang >/dev/null && [[ -x $tools/root/usr/bin/clang ]]; then
    printf '#!/bin/sh\nLD_LIBRARY_PATH="%s" exec "%s" "$@"\n' "$tools/root/usr/lib64" "$tools/root/usr/bin/clang" >"$stage/cc"
    chmod +x "$stage/cc"
    export BLOOD_CC=$stage/cc
fi

# Copies a file only if it changed, so that incremental builds stay fast.
put() { cmp -s "$1" "$2" || cp "$1" "$2"; }
rm -f "${stage:?}"/*.blood "${stage:?}"/picture/*
for file in "$here"/*.blood "$here/package.lock"; do put "$file" "$stage/${file##*/}"; done
for file in "$here"/picture/*; do put "$file" "$stage/picture/${file##*/}"; done
put "$root/engine-blood/codec_still.blood" "$stage/codec_still.blood"
# The kernels are C exports, which Blood code cannot call. The staged copies
# drop that attribute.
for area in codecs files ingest pixels; do
    mkdir -p "$stage/kernels/$area"
    for file in "$root/kernels/$area"/*.blood; do
        sed '/^@export(/d' "$file" >"$stage/kernels/$area/${file##*/}"
    done
done
mkdir -p "$stage/kernels/catalog"
sed '/^@export(/d' "$root/kernels/catalog/sidecar.blood" >"$stage/kernels/catalog/sidecar.blood"
cd "$stage"
case ${SHADOWROOM_REMOTE_VERB:-build} in
    check|lint) exec "$blood" "$SHADOWROOM_REMOTE_VERB" ;;
    test) exec "$blood" test --release --engine native ;;
    build) ;;
    *) echo "Set SHADOWROOM_REMOTE_VERB to build, check, test or lint." >&2; exit 1 ;;
esac
built=$stage/shadowroom-remote
"$blood" build shadowroom.remote.main "${SHADOWROOM_REMOTE_MODE:---release}" -o "$built"
# Only libc and libm belong here. Anything else came from a compiler wrapper.
extra=$(ldd "$built" | awk '{print $1}' | grep -vE '^(linux-vdso|libc|libm|libdl|libpthread)\.so|ld-linux' || true)
if [[ -n $extra ]]; then
    printf 'BLOOD_CC links libraries the helper must not have:\n%s\n' "$extra" >&2
    exit 1
fi
# Replace the old program in one step, even while it runs.
install -m 755 -- "$built" "$output.new.$$"
mv -f "$output.new.$$" "$output"
