#!/usr/bin/env bash
# Verify the files produced by `make install` without touching a live audio
# server, display or tray host.
set -euo pipefail
[[ $# -eq 1 ]] || { echo "usage: $0 <install-prefix>" >&2; exit 2; }
prefix=$1
failures=0
need() { [[ -e "$prefix/$1" ]] || { echo "install-smoke: missing $1" >&2; failures=$((failures + 1)); }; }

need bin/pipeduck
need share/applications/io.github.errusso.PipeDuck.desktop
need share/icons/hicolor/48x48/apps/pipeduck.png
need share/man/man1/pipeduck.1
need share/doc/pipeduck/README.md
[[ -x "$prefix/bin/pipeduck" ]] || { echo "install-smoke: binary not executable" >&2; failures=$((failures + 1)); }
"$prefix/bin/pipeduck" --version >/dev/null || { echo "install-smoke: --version failed" >&2; failures=$((failures + 1)); }
XDG_CONFIG_HOME=$(mktemp -d) "$prefix/bin/pipeduck" config-path >/dev/null || { echo "install-smoke: config-path failed" >&2; failures=$((failures + 1)); }

(( failures == 0 )) || exit 1
echo "install-smoke: ok"
