#!/usr/bin/env bash
# Compile the MCP server: mcp-blood/build.sh /absolute/path/shadowroom-mcp
# BLOOD names the compiler, BLOOD_CC the C compiler. Everything generated stays in the staging folder.
set -euo pipefail
here=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
blood=${BLOOD:-blood}
output=${1:?usage: build.sh OUTPUT_ABSOLUTE_PATH}
[[ $output == /* ]] || { echo "The output path must be absolute." >&2; exit 1; }
tools=$HOME/.local/share/chillifries-toolchain
if [[ -d $tools/bin ]]; then PATH=$PATH:$tools/bin; fi
export BLOOD_TOOLCHAIN=local
stage=${SHADOWROOM_MCP_STAGE:-${XDG_CACHE_HOME:-$HOME/.cache}/t3-tmp/shadowroom-mcp-stage}
mkdir -p "$stage" "$(dirname -- "$output")"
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
rm -f "${stage:?}"/*.blood
cp "$here"/*.blood "$stage/"
# The tool list and the check of arguments belong to the desktop. The copy here lets `blood check`
# run in this folder; a server with other tools than the desktop must not be built.
if ! sed 's/^namespace shadowroom\.desktop$/namespace shadowroom.mcp/' "$here/../desktop-blood/live_tools.blood" | cmp -s - "$here/live_tools.blood"; then
    echo "mcp-blood/live_tools.blood differs from desktop-blood/live_tools.blood. Update it with:" >&2
    echo "sed 's/^namespace shadowroom\.desktop\$/namespace shadowroom.mcp/' desktop-blood/live_tools.blood > mcp-blood/live_tools.blood" >&2
    exit 1
fi
cd "$stage"
built=$stage/shadowroom-mcp
"$blood" build shadowroom.mcp.main "${SHADOWROOM_MCP_MODE:---release}" -o "$built"
# The server needs libc and libm. Anything else came from the C compiler wrapper.
extra=$(ldd "$built" | awk '{print $1}' | grep -vE '^(linux-vdso|libc|libm|libdl|libpthread)\.so|ld-linux' || true)
if [[ -n $extra ]]; then
    printf 'BLOOD_CC links libraries the server must not have:\n%s\n' "$extra" >&2
    exit 1
fi
# Replace the old program in one step, even while it runs.
cp "$built" "$output.new.$$"
mv -f "$output.new.$$" "$output"
