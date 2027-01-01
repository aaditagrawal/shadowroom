#!/usr/bin/env bash
# Exercise a clean source distribution. Only the self-contained source and its digest are published as CI artifacts.
set -euo pipefail
umask 077
root=$(cd "$(dirname "$(realpath "$0")")/.." && pwd)
output=${1:-$root/dist}
mkdir -p "$output"
output=$(realpath "$output")
work=$(mktemp -d "${TMPDIR:-/tmp}/shadowroom-ci.XXXXXXXX")
trap 'rm -rf -- "$work"' EXIT
name=shadowroom-blood-source.tar.xz
cd "$root"
uv run --no-project python scripts/release-metadata.py
"$root/scripts/blood-native/archive" "$work/$name"
tar -C "$work" --no-same-owner -xJf "$work/$name"
cd "$work/shadowroom-blood"
uv run --no-project python scripts/release-metadata.py --source-only
make -j1 prepare
make -j1 test
make -j1 build
make -j1 verify
make -j1 workflows
scripts/build-agent.sh test
# Compare archives from the checkout and the independently extracted distribution.
scripts/blood-native/archive "$work/repacked.tar.xz"
cmp "$work/$name" "$work/repacked.tar.xz"
if [[ -e "$output/$name" || -L "$output/$name" ]]; then
    if [[ ! -f $output/$name || -L $output/$name ]] || ! cmp "$work/$name" "$output/$name"; then
        echo 'Choose an output directory without a conflicting bundle.' >&2
        exit 1
    fi
else
    cp --no-clobber --reflink=auto "$work/$name" "$output/"
    cmp "$work/$name" "$output/$name"
fi
(cd "$output"; sha256sum "$name") >"$work/$name.sha256"
if [[ -e "$output/$name.sha256" || -L "$output/$name.sha256" ]]; then
    [[ -f $output/$name.sha256 && ! -L $output/$name.sha256 ]] || exit 1
    cmp "$work/$name.sha256" "$output/$name.sha256"
else
    cp --no-clobber "$work/$name.sha256" "$output/"
fi
(cd "$output"; sha256sum -c "$name.sha256")
