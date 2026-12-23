#!/usr/bin/env bash
# Compile kernels/*.blood into the static library the `blood` Cargo feature links.
# Needs Clang 16 or newer. Without one, runs the same build in a Podman container.
set -euo pipefail
root=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)
version=0.0.19
toolchains=${SHADOWROOM_BLOOD_ROOT:-"$root/.local/blood"}
blood_dir="$toolchains/toolchains/v$version"
target=${1:-x86_64-unknown-linux-gnu}
output=${SHADOWROOM_KERNELS_DIR:-"$root/.local/kernels/$target"}
image=${SHADOWROOM_KERNELS_IMAGE:-localhost/shadowroom-blood:f45}
cache=${SHADOWROOM_BLOOD_CACHE:-"$root/.local/blood-cache"}

if [[ ! -x "$blood_dir/blood" ]]; then
    archive="$root/.local/release-inputs/blood-$version-linux-x86_64.tar.gz"
    [[ -f "$archive" ]] || {
        printf 'Blood %s is not in %s. On Linux x86_64, fetch the pinned compiler first:\n' "$version" "$toolchains" >&2
        printf '%s\n' 'uv run --no-project python scripts/fetch-release-inputs.py --kind blood-linux-x86_64 --output .local/release-inputs' >&2
        exit 1
    }
    sha256=$(sed -n "/\"name\": \"blood-$version-linux-x86_64.tar.gz\"/,/}/s/.*\"sha256\": \"\([0-9a-f]*\)\".*/\1/p" \
        "$root/packaging/release-inputs.json")
    printf '%s  %s\n' "$sha256" "$archive" | sha256sum --check --strict --quiet
    # Extract beside the final path, so an interrupted run leaves no toolchain.
    mkdir -p "$toolchains/toolchains"
    staging=$(mktemp -d "$toolchains/toolchains/.staging.XXXXXX")
    trap 'rm -rf -- "$staging"' EXIT
    tar -xzf "$archive" -C "$staging" --no-same-owner
    chmod 755 "$staging"
    mv -T "$staging" "$blood_dir"
fi
mkdir -p "$output" "$cache"
arguments=(build shadowroom --emit staticlib --target "$target")
# Neither path may reach the network or pick up a different compiler.
export BLOOD_TOOLCHAIN=local BLOOD_OFFLINE=1
if [[ -n ${BLOOD_CC:-} ]] || command -v clang >/dev/null; then
    cd "$root/kernels"
    "$blood_dir/blood" check
    "$blood_dir/blood" "${arguments[@]}" -o "$output/libshadowroom_kernels.a"
else
    podman image exists "$image" || podman build -t "$image" "$root/packaging/blood"
    run=(podman run --rm --network none -e BLOOD_TOOLCHAIN -e BLOOD_OFFLINE -e HOME=/cache
        -v "$cache:/cache:z" -v "$blood_dir:/opt/blood:ro,z" -v "$root/kernels:/src/kernels:z"
        -v "$output:/out:z" -w /src/kernels "$image" /opt/blood/blood)
    "${run[@]}" check
    "${run[@]}" "${arguments[@]}" -o /out/libshadowroom_kernels.a
fi
