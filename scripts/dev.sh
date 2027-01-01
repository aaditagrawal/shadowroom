#!/usr/bin/env bash
# Single development entry point for the desktop, engine and protocol helpers.
set -euo pipefail
here=$(dirname "$(realpath "$0")")/blood-native
command=${1:-build}
if (( $# )); then shift; fi
case "$command" in
    prepare|build|core|check) exec "$here/build" "$command" "$@" ;;
    test|test-desktop|test-core) exec "$here/build" test "$@" ;;
    release) exec "$here/build" ;;
    run) exec "$here/run" "$@" ;;
    cli|mcp|remote) exec "$here/run" "--$command" "$@" ;;
    verify|smoke|live|workflows|archive) exec "$here/$command" "$@" ;;
    install) exec "$here/launchers" install ;;
    uninstall) exec "$here/launchers" remove ;;
    *) echo "Usage: $0 {prepare|check|test|build|run|cli|mcp|remote|smoke|live|workflows|verify|archive|install|uninstall} [arguments ...]" >&2; exit 2 ;;
esac
