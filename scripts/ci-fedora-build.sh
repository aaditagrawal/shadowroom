#!/usr/bin/env bash
# Build the committed, vendored SRPM offline, then verify local RPM installation.
set -euo pipefail
project_root=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)
cd "$project_root"
engine=${CONTAINER_ENGINE:-docker}
image=${SHADOWROOM_RPM_BUILD_IMAGE:-shadowroom-release-fedora44:ci}
runtime_image=$(awk '$1 == "FROM" { print $2; exit }' packaging/rpm/Containerfile)
[[ $runtime_image == *@sha256:* ]] || { printf '%s\n' 'Fedora runtime base must be pinned by digest.' >&2; exit 1; }
engine_options=()
if [[ $(basename "$engine") == podman ]]; then engine_options+=(--userns=keep-id); fi
rust_sysroot=$(rustc --print sysroot)
mkdir -p .local/ci-rpm/target dist
# Only Cargo's target survives a run. An empty workspace keeps repeated local
# builds from picking up an earlier RPM, vendor tree or generated source.
work=$(mktemp -d "$project_root/.local/ci-rpm/build.XXXXXXXX")
trap 'rm -rf -- "$work"' EXIT
mkdir "$work/home" "$work/target"
"$engine" run --rm --network=none "${engine_options[@]}" --security-opt label=disable \
    --user "$(id -u):$(id -g)" -v "$work:/output" \
    -v "$project_root/.local/ci-rpm/target:/output/target" \
    -v "$project_root/.local/ci-rpm/sources:/inputs:ro" \
    -v "$rust_sysroot:/opt/rust:ro" \
    -e HOME=/output/home -e SHADOWROOM_RPM_TARGET_DIR=/output/target \
    -e SHADOWROOM_RPM_VENDOR_DIR=/output/rpm-vendor \
    -e SHADOWROOM_CACHED_XATTR="${SHADOWROOM_CACHED_XATTR:-false}" \
    -e PATH=/opt/rust/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin \
    -e CARGO_INCREMENTAL=0 "$image" bash -euo pipefail -c '
        rpmbuild --rebuild /inputs/*.src.rpm \
            --define "_topdir /output/rpm" --define "_smp_build_ncpus $(nproc)"
    '
cp .local/ci-rpm/sources/*.src.rpm dist/
for package in "$work"/rpm/RPMS/x86_64/shadowroom-[0-9]*.x86_64.rpm; do
    [[ -f "$package" ]] || { printf '%s\n' 'Main RPM was not built.' >&2; exit 1; }
    cp "$package" dist/
done
# DNF resolves runtime dependencies in the clean, pinned Fedora base so installed
# build dependencies cannot mask missing Requires. This does not use COPR.
"$engine" run --rm --security-opt label=disable -v "$work/rpm/RPMS/x86_64:/artifacts:ro" \
    "$runtime_image" bash -euo pipefail -c '
        # A slow mirror can spend minutes trickling the updates index.
        # Let DNF try another after 15 s below 64 KiB/s. Only prefetch
        # metadata this way so slower networks can still install normally.
        if ! dnf --setopt=minrate=65536 --setopt=timeout=15 makecache; then
            echo "Metadata prefetch failed. Retrying with normal DNF settings." >&2
        fi
        dnf -y --setopt=install_weak_deps=False --setopt=max_parallel_downloads=12 install /artifacts/shadowroom-[0-9]*.x86_64.rpm
        rpm -q turbojpeg
        rpm -V turbojpeg
        # Fedora container images may set tsflags=nodocs. Check the package
        # manifest even when the clean install omits documentation.
        rpm -qpl /artifacts/shadowroom-[0-9]*.x86_64.rpm > /tmp/shadowroom-files
        for file in index.html guide.js guide.css images/import.png images/deep-check.png type/DM-Sans.ttf type/OFL.txt; do
            grep -Fx "/usr/share/doc/shadowroom/docs/guide/$file" /tmp/shadowroom-files
        done
        shadowroom --help
        shadowroom-remote --version
        rpm -q --requires shadowroom
    '
uv run --no-project python scripts/release-checksums.py dist
