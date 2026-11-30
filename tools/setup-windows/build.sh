#!/usr/bin/env bash
# Builds the Release files into dist/: setup.exe (Windows, from this folder's
# Go program) and install.sh (Linux). Needs Go 1.22 or later; no C compiler.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
mkdir -p "$root/dist"
cd "$here"
GOOS=windows GOARCH=amd64 CGO_ENABLED=0 go build -trimpath -ldflags "-s -w" -o "$root/dist/setup.exe" .
install -m 755 "$root/install.sh" "$root/dist/install.sh"
( cd "$root/dist" && sha256sum setup.exe install.sh > SHA256SUMS )
ls -l "$root/dist"
