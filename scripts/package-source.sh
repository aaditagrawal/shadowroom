#!/usr/bin/env bash
# Create a source release of the committed public tree. Untracked screenshots,
# manifests and local evidence can never get in.
set -euo pipefail
project_root=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)
cd -- "$project_root"
version=$(sed -n 's/^version = "\([0-9.]*\)"$/\1/p' Cargo.toml | head -n 1)
[[ -n "$version" ]] || { printf '%s\n' 'No version in Cargo.toml.' >&2; exit 1; }
prefix="shadowroom-$version"
output=${1:-"$project_root/dist/$prefix-source.tar.gz"}
[[ ! -e "$output" ]] || { printf 'Refusing existing output: %s\n' "$output" >&2; exit 1; }
mkdir -p -- "$(dirname -- "$output")"
partial=$(mktemp "$output.XXXXXX")
trap 'rm -f -- "$partial"' EXIT
git archive --format=tar --prefix="$prefix/" HEAD -- . \
    ':(exclude)*/contact-sheet.png' ':(exclude)*/contact-sheet.svg' | gzip -n > "$partial"
chmod 644 "$partial"
mv -- "$partial" "$output"
cd -- "$(dirname -- "$output")"
name=$(basename -- "$output")
if command -v sha256sum >/dev/null; then sha256sum "$name"; else shasum -a 256 "$name"; fi > "$name.sha256"
printf '%s\n' "$output"
